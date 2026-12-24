use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;

use crate::annotate::model::{RgbaFrame, TranscriptData, TranscriptSegment, WordTiming};

pub fn path() -> Result<PathBuf> {
    let raw_exe = std::env::current_exe().context("Could not locate the app binary")?;
    let exe = std::fs::canonicalize(&raw_exe).unwrap_or(raw_exe);
    exe.ancestors()
        .skip(1)
        .take(2)
        .map(|dir| dir.join("scrawl-helper"))
        .find(|path| path.is_file())
        .context("scrawl-helper is missing; rebuild Bespoke")
}

fn run<T: for<'de> Deserialize<'de>>(args: &[&std::ffi::OsStr], timeout: Duration) -> Result<T> {
    run_program(&path()?, args, timeout)
}

fn run_program<T: for<'de> Deserialize<'de>>(
    program: &Path,
    args: &[&std::ffi::OsStr],
    timeout: Duration,
) -> Result<T> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Could not start scrawl-helper")?;
    let mut stdout = child.stdout.take().context("No helper stdout")?;
    let mut stderr = child.stderr.take().context("No helper stderr")?;
    let caller = std::thread::current();
    let eof = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let reader_eof = std::sync::Arc::clone(&eof);
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = stdout.read_to_end(&mut out);
        reader_eof.store(true, std::sync::atomic::Ordering::Release);
        caller.unpark();
        out
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if eof.load(std::sync::atomic::Ordering::Acquire) {
            break child.wait()?;
        }
        let now = Instant::now();
        if now >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!("scrawl-helper {:?} timed out", args.first());
        }
        std::thread::park_timeout(deadline - now);
    };
    let out = reader.join().unwrap_or_default();
    if !status.success() {
        let mut message = String::new();
        let _ = stderr.read_to_string(&mut message);
        bail!("{}", message.trim());
    }
    serde_json::from_slice(&out).context("Invalid scrawl-helper output")
}

fn os(s: &str) -> &std::ffi::OsStr {
    std::ffi::OsStr::new(s)
}

pub fn permissions() -> Result<
    std::collections::BTreeMap<
        crate::annotate::permissions::Permission,
        crate::annotate::permissions::Status,
    >,
> {
    run(&[os("permissions")], Duration::from_secs(5))
}

#[derive(Deserialize)]
struct Transcript {
    #[serde(default)]
    engine: Option<String>,
    locale: String,
    text: String,
    segments: Vec<TranscriptSegment>,
    words: Vec<WordTiming>,
    #[serde(default)]
    missing: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

pub fn transcribe(audio: &Path, contextual_strings: &[String]) -> Result<TranscriptData> {
    let contextual = serde_json::to_string(contextual_strings)
        .context("Could not encode the contextual strings")?;
    let mut args = vec![os("transcribe"), audio.as_os_str()];
    if !contextual_strings.is_empty() {
        args.extend([os("--contextual-strings"), os(&contextual)]);
    }
    let transcript: Transcript = run(&args, Duration::from_secs(180))?;
    let engine = transcript
        .engine
        .unwrap_or_else(|| "SpeechTranscriber".into());
    let missing = transcript.missing.map(|why| {
        crate::annotate::speech_model::missing(
            &why,
            &transcript.locale,
            transcript.error.as_deref(),
        )
    });
    Ok(TranscriptData {
        source: if missing.is_some() {
            "offline".into()
        } else {
            "speech-analyzer".into()
        },
        model: Some(format!("{engine} {}", transcript.locale)),
        text: transcript.text,
        segments: transcript.segments,
        words: transcript.words,
        estimated: false,
        missing,
    })
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct SpeechModelLine {
    pub status: String,
    #[serde(default)]
    pub engine: Option<String>,
    #[serde(default)]
    pub locale: Option<String>,
    #[serde(default)]
    pub progress: Option<f64>,
    #[serde(default)]
    pub error: Option<String>,
}

pub fn install_speech_model(mut line: impl FnMut(SpeechModelLine)) -> Result<()> {
    let mut child = Command::new(path()?)
        .args(["speech-model", "--install"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Could not start scrawl-helper")?;
    let stdout = child.stdout.take().context("No helper stdout")?;
    for text in BufReader::new(stdout).lines().map_while(Result::ok) {
        if let Ok(parsed) = serde_json::from_str(&text) {
            line(parsed);
        }
    }
    let status = child.wait()?;
    if !status.success() {
        let mut message = String::new();
        if let Some(mut stderr) = child.stderr.take() {
            let _ = stderr.read_to_string(&mut message);
        }
        bail!("{}", message.trim());
    }
    Ok(())
}

pub struct VideoExport<'a> {
    pub movie: &'a Path,
    pub narration: Option<&'a Path>,
    pub out: &'a Path,
    pub video_offset_ms: u64,
    pub frames: u64,
    pub fps: u64,
}

/// Runs the export. `marks` gets the video's width and height, and writes one record per frame to
/// the helper, in the format `swift/annotate-helper/Export.swift` describes. `progress` gets how
/// many frames are encoded, which trails the records written: the pipe holds minutes of them.
pub fn export_video(
    export: &VideoExport,
    marks: impl FnOnce(u32, u32, &mut dyn Write) -> Result<()> + Send,
    mut progress: impl FnMut(u64),
) -> Result<()> {
    #[derive(Deserialize)]
    struct Size {
        width: u32,
        height: u32,
    }
    #[derive(Deserialize)]
    struct Encoded {
        encoded: u64,
    }

    let mut command = Command::new(path()?);
    command
        .arg("export-video")
        .arg(export.movie)
        .arg("--out")
        .arg(export.out)
        .args(["--offset-ms", &export.video_offset_ms.to_string()])
        .args(["--frames", &export.frames.to_string()])
        .args(["--fps", &export.fps.to_string()]);
    if let Some(narration) = export.narration {
        command.arg("--narration").arg(narration);
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Could not start scrawl-helper")?;
    let stdin = child.stdin.take().context("No helper stdin")?;
    let stdout = child.stdout.take().context("No helper stdout")?;
    let mut stderr = child.stderr.take().context("No helper stderr")?;

    let mut lines = BufReader::new(stdout).lines().map_while(Result::ok);
    let size = lines
        .next()
        .and_then(|line| serde_json::from_str::<Size>(&line).ok());
    std::thread::scope(|scope| {
        let message = scope.spawn(move || {
            let mut message = String::new();
            let _ = stderr.read_to_string(&mut message);
            message
        });
        let sent = scope.spawn(move || {
            let mut pipe = BufWriter::new(stdin);
            let Size { width, height } = size.context("scrawl-helper sent no video size")?;
            marks(width, height, &mut pipe)?;
            pipe.flush().context("scrawl-helper stopped reading marks")
        });
        for line in lines {
            if let Ok(Encoded { encoded }) = serde_json::from_str(&line) {
                progress(encoded);
            }
        }
        let status = child.wait()?;
        if !status.success() {
            let message = message.join().unwrap_or_default();
            bail!("scrawl-helper failed ({status}): {}", message.trim());
        }
        sent.join()
            .map_err(|_| anyhow::anyhow!("Drawing the marks panicked"))?
    })
}

/// Copies the marked video at `marked` to `out`, with the narration as its sound. The last frame holds
/// until `length_ms`.
pub fn copy_video(
    marked: &Path,
    narration: Option<&Path>,
    out: &Path,
    length_ms: u64,
) -> Result<()> {
    #[derive(Deserialize)]
    struct Copied {
        frames: u64,
    }
    let length = length_ms.to_string();
    let mut args = vec![
        os("copy-video"),
        marked.as_os_str(),
        os("--out"),
        out.as_os_str(),
        os("--length-ms"),
        os(&length),
    ];
    if let Some(narration) = narration {
        args.extend([os("--narration"), narration.as_os_str()]);
    }
    let copied: Copied = run(&args, Duration::from_secs(300))?;
    ensure!(copied.frames > 0, "The marked video has no frames");
    Ok(())
}

#[derive(Deserialize)]
struct FrameFile {
    t: u64,
    width: u32,
    height: u32,
    file: PathBuf,
}

pub fn frames(movie: &Path, times: &[u64]) -> Result<Vec<RgbaFrame>> {
    if times.is_empty() {
        return Ok(Vec::new());
    }
    let dir = std::env::temp_dir().join(format!(
        "annotate-frames-{}",
        crate::annotate::bundle::make_bundle_id()
    ));
    let at = times
        .iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let result: Result<Vec<FrameFile>> = run(
        &[
            os("frames"),
            movie.as_os_str(),
            os("--out-dir"),
            dir.as_os_str(),
            os("--at"),
            os(&at),
        ],
        Duration::from_secs(300),
    );
    let frames = result.and_then(|files| {
        if files.len() <= 1 {
            return files.iter().map(read_frame).collect();
        }
        let chunk_size = files.len().div_ceil(6);
        std::thread::scope(|scope| -> Result<Vec<RgbaFrame>> {
            let workers: Vec<_> = files
                .chunks(chunk_size)
                .map(|chunk| {
                    scope.spawn(move || chunk.iter().map(read_frame).collect::<Result<Vec<_>>>())
                })
                .collect();
            let mut out = Vec::with_capacity(files.len());
            for worker in workers {
                out.extend(
                    worker
                        .join()
                        .map_err(|_| anyhow::anyhow!("Frame read worker panicked"))??,
                );
            }
            Ok(out)
        })
    });
    std::thread::spawn(move || {
        let _ = std::fs::remove_dir_all(dir);
    });
    frames
}

fn read_frame(file: &FrameFile) -> Result<RgbaFrame> {
    let rgba = std::fs::read(&file.file)?;
    ensure!(
        rgba.len() == file.width as usize * file.height as usize * 4,
        "Truncated helper frame"
    );
    Ok(RgbaFrame::new(file.t, file.width, file.height, rgba))
}
