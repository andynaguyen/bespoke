use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::annotate::model::CaptureBundle;

/// The `annotate` folder in Bespoke's data folder. `None` without a running Bespoke, as in tests.
pub fn annotate_dir() -> Option<PathBuf> {
    crate::annotate::data_dir(crate::app_handle::AppHandle::try_global()?)
}

pub fn default_captures_dir() -> Option<PathBuf> {
    annotate_dir().map(|dir| dir.join("captures"))
}

/// How many captures the Captures page lists.
pub const LIBRARY_SIZE: usize = 120;

/// How far the clock can step back between a capture finishing and its manifest's modification
/// time, or a copy round that time down, with the listing still in order.
const CLOCK_SLACK_MS: u64 = 60 * 60 * 1000;

/// The newest `limit` captures in the captures folder, newest first.
pub fn recent_captures(limit: usize) -> Vec<Capture> {
    default_captures_dir().map_or_else(Vec::new, |dir| Capture::recent(&dir, limit))
}

/// Opens the captures folder in Finder, creating it first.
pub fn show_captures() {
    let Some(dir) = default_captures_dir() else {
        return;
    };
    let _ = std::fs::create_dir_all(&dir);
    let _ = open_path(&dir);
}

/// The folder, length, marks and app of a finished capture, for Bespoke's Stats page and Triage
/// dialog.
#[derive(Clone, Debug)]
pub struct Finished {
    pub dir: PathBuf,
    pub created_at_ms: u64,
    pub duration_ms: u64,
    pub marks: usize,
    pub app: Option<String>,
}

impl Finished {
    pub(crate) fn of(dir: &Path, bundle: &CaptureBundle) -> Self {
        Self {
            dir: dir.to_path_buf(),
            created_at_ms: bundle.created_at_ms,
            duration_ms: bundle.duration_ms,
            marks: bundle.marks.len(),
            app: bundle.target.app.clone(),
        }
    }

    pub fn duration(&self) -> String {
        crate::annotate::model::format_clock(self.duration_ms)
    }
}

/// The newest capture on disk, found without reading every capture's manifest.
pub fn newest_capture() -> Option<Finished> {
    Capture::newest(&default_captures_dir()?).map(|capture| capture.finished())
}

/// Every capture on disk, newest first.
pub fn finished_captures() -> Vec<Finished> {
    recent_captures(usize::MAX)
        .iter()
        .map(Capture::finished)
        .collect()
}

pub fn open_path(target: &Path) -> Result<()> {
    let status = Command::new("/usr/bin/open").arg(target).status()?;
    ensure!(status.success(), "open {} failed", target.display());
    Ok(())
}

pub fn resolve_bundle_dir(path_or_id: &Path) -> Result<PathBuf> {
    if path_or_id == Path::new("latest") {
        return newest_saved_bundle(&default_captures_dir().context("No captures folder")?);
    }
    let mut path = path_or_id.to_owned();
    if path.file_name().is_some_and(|name| name == "scrawl.json") {
        path = path
            .parent()
            .context("Missing bundle directory")?
            .to_owned();
        if path.as_os_str().is_empty() {
            path = PathBuf::from(".");
        }
    }
    if !path.exists()
        && path.components().count() == 1
        && let Some(captures) = default_captures_dir()
    {
        path = captures.join(&path);
        if path.extension().is_none() {
            path.set_extension("scrawl");
        }
    }
    ensure!(
        path.is_dir(),
        "Bundle directory not found: {}",
        path.display()
    );
    let path = path
        .canonicalize()
        .with_context(|| format!("Could not resolve {}", path.display()))?;
    ensure!(
        path.extension().is_some_and(|ext| ext == "scrawl"),
        "Expected a .scrawl directory: {}",
        path.display()
    );
    Ok(path)
}

/// The creation time a bundle's folder name carries: `bespoke-<ms>-…`, or `scrawl-<ms>-…` for
/// bundles from before the rename.
pub(crate) fn created_ms_in_name(dir: &Path) -> Option<u64> {
    let name = dir.file_stem()?.to_str()?;
    name.strip_prefix("bespoke-")
        .or_else(|| name.strip_prefix("scrawl-"))?
        .split('-')
        .next()?
        .parse()
        .ok()
}

/// The latest a bundle can have finished, found without opening its manifest. The app takes the
/// finish time just before it writes the manifest, so the file's modification time is later.
/// `u64::MAX` when only the manifest can tell: the name has no start time, or one after the
/// modification time, from a clock turned back or a copy that lost its times. `None` without a
/// manifest.
fn latest_finish_ms(dir: &Path) -> Option<u64> {
    let modified = fs::metadata(dir.join("scrawl.json"))
        .ok()?
        .modified()
        .ok()?;
    let modified_ms = modified
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    Some(match created_ms_in_name(dir) {
        Some(started_ms) if started_ms <= modified_ms => modified_ms.saturating_add(CLOCK_SLACK_MS),
        _ => u64::MAX,
    })
}

/// The newest `limit` bundles among `paths`, keyed by when each finished, then by the order that
/// `load` gives bundles that finished together. Loads the ones that could be the newest first, and
/// stops once the rest are too old.
fn newest_bundles<K: Ord, T>(
    paths: impl Iterator<Item = PathBuf>,
    limit: usize,
    load: impl Fn(usize, PathBuf) -> Option<(u64, K, T)>,
) -> BTreeMap<(Reverse<u64>, K), T> {
    let mut unread: Vec<_> = paths
        .filter(|path| path.extension().is_some_and(|ext| ext == "scrawl"))
        .enumerate()
        .filter_map(|(index, path)| Some((latest_finish_ms(&path)?, index, path)))
        .collect();
    unread.sort_unstable_by_key(|(latest_ms, index, _)| (Reverse(*latest_ms), *index));
    let mut newest = BTreeMap::new();
    for (latest_ms, index, path) in unread {
        let oldest = newest.last_key_value();
        if newest.len() == limit
            && oldest.is_none_or(|((Reverse(created_ms), _), _)| *created_ms > latest_ms)
        {
            break;
        }
        if let Some((created_ms, order, bundle)) = load(index, path) {
            newest.insert((Reverse(created_ms), order), bundle);
            if newest.len() > limit {
                newest.pop_last();
            }
        }
    }
    newest
}

fn newest_saved_bundle(captures: &Path) -> Result<PathBuf> {
    let paths = fs::read_dir(captures)
        .and_then(|entries| {
            entries
                .map(|entry| Ok(entry?.path()))
                .collect::<std::io::Result<Vec<_>>>()
        })
        .with_context(|| format!("Could not read {}", captures.display()))?;
    // Of bundles that finished together, the last path is the newest.
    let newest = newest_bundles(paths.into_iter(), 1, |_, path| {
        Some((read_manifest(&path).ok()?.created_at_ms, Reverse(path), ()))
    });
    let ((_, Reverse(path)), ()) = newest
        .into_iter()
        .next()
        .context("No .scrawl captures found")?;
    path.canonicalize().map_err(Into::into)
}

fn read_manifest(directory: &Path) -> Result<CaptureBundle> {
    #[cfg(test)]
    tests::MANIFESTS_READ.with(|count| count.set(count.get() + 1));
    let path = directory.join("scrawl.json");
    serde_json::from_slice(
        &fs::read(&path).with_context(|| format!("Could not read {}", path.display()))?,
    )
    .with_context(|| format!("Invalid bundle manifest: {}", path.display()))
}

pub fn load_bundle(bundle_dir: &Path) -> Result<(PathBuf, CaptureBundle)> {
    let directory = resolve_bundle_dir(bundle_dir)?;
    let bundle = read_manifest(&directory)?;
    Ok((directory, bundle))
}

pub struct Capture {
    dir: PathBuf,
    bundle: CaptureBundle,
}

#[derive(Clone, Debug, PartialEq)]
pub struct KeyframeRow {
    pub index: usize,
    pub clock: String,
    pub action: String,
    pub said: Option<String>,
    pub mark: bool,
    pub path: PathBuf,
}

impl Capture {
    pub fn find(captures: &Path, reference: &str) -> Result<Self> {
        let reference = reference.trim();
        if reference.is_empty() || reference == "latest" {
            return Self::load(&newest_saved_bundle(captures)?);
        }
        let names: Vec<_> = Path::new(reference)
            .components()
            .filter_map(|part| match part {
                Component::Normal(name) => Some(name),
                _ => None,
            })
            .collect();
        let name = match names.iter().rev().find(|name| {
            Path::new(name)
                .extension()
                .is_some_and(|ext| ext == "scrawl")
        }) {
            Some(name) => name.to_os_string(),
            None if names.len() == 1 => {
                let mut name = names[0].to_os_string();
                name.push(".scrawl");
                name
            }
            None => bail!("Not a capture: {reference}"),
        };
        let dir = captures.join(&name);
        ensure!(
            dir.join("scrawl.json").is_file(),
            "No capture named {}",
            Path::new(&name).with_extension("").display()
        );
        Self::load(&dir)
    }

    /// The newest `limit` captures, newest first.
    pub fn recent(captures: &Path, limit: usize) -> Vec<Self> {
        let Ok(entries) = fs::read_dir(captures) else {
            return Vec::new();
        };
        let paths = entries.flatten().map(|entry| entry.path());
        newest_bundles(paths, limit, |index, path| {
            let capture = Self::load(&path).ok()?;
            Some((capture.created_at_ms(), index, capture))
        })
        .into_values()
        .collect()
    }

    pub(crate) fn load(dir: &Path) -> Result<Self> {
        let (dir, bundle) = load_bundle(dir)?;
        Ok(Self { dir, bundle })
    }

    pub fn id(&self) -> String {
        self.dir
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    pub fn created_at_ms(&self) -> u64 {
        self.bundle.created_at_ms
    }

    pub fn duration(&self) -> String {
        crate::annotate::model::format_clock(self.bundle.duration_ms)
    }

    pub fn target(&self) -> String {
        crate::annotate::sketch::target_label(&self.bundle.target)
    }

    pub fn keyframe_count(&self) -> usize {
        self.bundle.keyframes.len()
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn marks(&self) -> usize {
        self.bundle.marks.len()
    }

    pub fn keyframe_rows(&self) -> Vec<KeyframeRow> {
        self.bundle
            .keyframes
            .iter()
            .filter_map(|keyframe| {
                let path = self.file(&keyframe.file).ok()?;
                let action = keyframe
                    .event
                    .split(" (")
                    .next()
                    .unwrap_or(&keyframe.event)
                    .trim()
                    .to_owned();
                Some(KeyframeRow {
                    index: keyframe.index,
                    clock: crate::annotate::model::format_clock(keyframe.t),
                    action,
                    said: keyframe
                        .said
                        .as_deref()
                        .map(str::trim)
                        .filter(|said| !said.is_empty())
                        .map(str::to_owned),
                    mark: keyframe.reason == crate::annotate::model::KeyframeReason::Mark
                        || keyframe.mark_id.is_some(),
                    path,
                })
            })
            .collect()
    }

    /// The image a capture's thumbnail is made from: its first keyframe, or its contact sheet.
    pub(crate) fn cover_image(&self) -> Option<PathBuf> {
        self.keyframe_rows()
            .into_iter()
            .next()
            .map(|row| row.path)
            .or_else(|| self.contact_sheet(false).ok())
    }

    pub(crate) fn finished(&self) -> Finished {
        Finished::of(&self.dir, &self.bundle)
    }

    /// The newest capture by the time in its folder's name. Reads only that capture's manifest.
    pub fn newest(captures: &Path) -> Option<Self> {
        fs::read_dir(captures)
            .ok()?
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "scrawl"))
            .filter_map(|path| Some((created_ms_in_name(&path)?, path)))
            .max_by_key(|(created_ms, _)| *created_ms)
            .and_then(|(_, path)| Self::load(&path).ok())
    }

    pub(crate) fn bundle(&self) -> &CaptureBundle {
        &self.bundle
    }

    pub(crate) fn movie(&self) -> Option<PathBuf> {
        self.file(self.bundle.video.as_deref()?).ok()
    }

    /// The video with the marks on it already, if the capture was made with Prepare Videos on.
    pub(crate) fn marked_video(&self) -> Option<PathBuf> {
        self.file(MARKED_VIDEO).ok()
    }

    pub(crate) fn narration(&self) -> Option<PathBuf> {
        self.file(self.bundle.audio.as_deref()?).ok()
    }

    pub fn note(&self) -> Option<&str> {
        self.bundle
            .note
            .as_deref()
            .map(str::trim)
            .filter(|note| !note.is_empty())
    }

    pub fn summary(&self) -> String {
        crate::annotate::sketch::summary_markdown(&self.bundle, Path::new(&self.id()))
    }

    pub fn contact_sheet(&self, full: bool) -> Result<PathBuf> {
        match &self.bundle.autocrop {
            Some(crop) if full => self.full_size_file(&crop.full_contact_sheet),
            _ => self.file(&self.bundle.contact_sheet),
        }
    }

    pub fn keyframe(&self, index: usize, full: bool) -> Result<(String, PathBuf)> {
        let keyframes = &self.bundle.keyframes;
        let Some(keyframe) = keyframes.iter().find(|keyframe| keyframe.index == index) else {
            match (keyframes.first(), keyframes.last()) {
                (Some(first), Some(last)) => bail!(
                    "No keyframe #{index}. This capture has #{} to #{}.",
                    first.index,
                    last.index
                ),
                _ => bail!("This capture has no keyframes."),
            }
        };
        let label = format!(
            "#{index} ({})",
            crate::annotate::model::format_clock(keyframe.t)
        );
        let path = match &self.bundle.autocrop {
            Some(crop) if full => {
                let name = Path::new(&keyframe.file)
                    .file_name()
                    .context("Keyframe has no file name")?;
                self.full_size_file(&Path::new(&crop.full_frames).join(name).to_string_lossy())?
            }
            _ => self.file(&keyframe.file)?,
        };
        Ok((label, path))
    }

    pub fn manifest(&self, include: &[&str]) -> Result<String> {
        let path = self.dir.join("scrawl.json");
        let mut manifest: serde_json::Value = serde_json::from_slice(
            &fs::read(&path).with_context(|| format!("Could not read {}", path.display()))?,
        )?;
        let object = manifest
            .as_object_mut()
            .context("scrawl.json isn't an object")?;
        for key in ["cursor", "windows"] {
            if !include.contains(&key) {
                object.remove(key);
            }
        }
        if !include.contains(&"strokes")
            && let Some(strokes) = object
                .get_mut("strokes")
                .and_then(serde_json::Value::as_array_mut)
        {
            for stroke in strokes
                .iter_mut()
                .filter_map(serde_json::Value::as_object_mut)
            {
                stroke.remove("pts");
            }
        }
        Ok(serde_json::to_string(&manifest)?)
    }

    fn file(&self, relative: &str) -> Result<PathBuf> {
        let relative = Path::new(relative);
        ensure!(
            relative
                .components()
                .all(|part| matches!(part, Component::Normal(_))),
            "Bundle file outside the bundle: {}",
            relative.display()
        );
        let path = self.dir.join(relative);
        ensure!(
            path.is_file(),
            "Missing from the capture: {}",
            relative.display()
        );
        Ok(path)
    }

    fn full_size_file(&self, relative: &str) -> Result<PathBuf> {
        self.file(relative).map_err(|_| {
            anyhow!(
                "The uncropped images are gone: Annotate deletes them with the video. Ask without full."
            )
        })
    }
}

pub fn copy_string_to_clipboard(content: &str) -> Result<()> {
    use objc2_app_kit::{NSPasteboard, NSPasteboardTypeString};
    use objc2_foundation::{NSArray, NSString};

    let text = NSString::from_str(content);
    let pasteboard = NSPasteboard::generalPasteboard();
    unsafe {
        let types = NSArray::from_slice(&[NSPasteboardTypeString]);
        pasteboard.clearContents();
        pasteboard.declareTypes_owner(&types, None);
        ensure!(
            pasteboard.setString_forType(&text, NSPasteboardTypeString),
            "Could not copy text to clipboard"
        );
    }
    Ok(())
}

pub fn copy_png_to_clipboard(png_bytes: &[u8]) -> Result<()> {
    use objc2_app_kit::{NSPasteboard, NSPasteboardTypePNG};
    use objc2_foundation::{NSArray, NSData};

    let data = NSData::with_bytes(png_bytes);
    let pasteboard = NSPasteboard::generalPasteboard();
    unsafe {
        let types = NSArray::from_slice(&[NSPasteboardTypePNG]);
        pasteboard.clearContents();
        pasteboard.declareTypes_owner(&types, None);
        ensure!(
            pasteboard.setData_forType(Some(&data), NSPasteboardTypePNG),
            "Could not copy PNG image to clipboard"
        );
    }
    Ok(())
}

pub fn copy_bundle_to_clipboard(bundle_dir: &Path) -> Result<()> {
    let (directory, bundle) = load_bundle(bundle_dir)?;
    let summary = crate::annotate::sketch::summary_markdown(&bundle, &directory);
    copy_string_to_clipboard(&summary)
}

pub fn paste_bundle_at_target(bundle_dir: &Path, click_target: Option<[f32; 2]>) -> Result<()> {
    if let Some([x, y]) = click_target {
        crate::annotate::capture::post_synthetic_click(f64::from(x), f64::from(y));
        std::thread::sleep(std::time::Duration::from_millis(65));
    } else {
        crate::annotate::capture::ensure_external_app_active();
    }
    paste_bundle_image_and_text(bundle_dir)
}

pub fn paste_bundle_image_and_text(bundle_dir: &Path) -> Result<()> {
    let (directory, bundle) = load_bundle(bundle_dir)?;
    let sheet_path = directory.join(&bundle.contact_sheet);
    let image = fs::read(&sheet_path).context("Could not read contact sheet")?;
    let summary = crate::annotate::sketch::summary_markdown(&bundle, &directory);

    crate::annotate::capture::wait_for_modifiers_released(350);

    if crate::annotate::capture::is_frontmost_terminal() {
        // In terminals (Ghostty / OpenCode TUI / Claude Code), pasting the image path first
        // resolves and attaches `[Image 1]`, and the second paste inserts the text summary.
        copy_string_to_clipboard(&sheet_path.display().to_string())?;
    } else {
        // In GUI apps (OpenCode Desktop, Slack, Linear, browsers), PNG-only attaches the image.
        copy_png_to_clipboard(&image)?;
    }
    std::thread::sleep(std::time::Duration::from_millis(20));
    crate::annotate::capture::post_synthetic_cmd_v();

    std::thread::sleep(std::time::Duration::from_millis(160));
    copy_string_to_clipboard(&summary)?;
    std::thread::sleep(std::time::Duration::from_millis(20));
    crate::annotate::capture::post_synthetic_cmd_v();
    Ok(())
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Config {
    #[serde(default)]
    pub autocrop: Option<serde_json::Value>,
}

fn log_config_once(message: String) {
    static SEEN: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    let mut seen = SEEN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !seen.contains(&message) {
        crate::annotate::capture::annotate_log(&message);
        seen.push(message);
    }
}

pub fn default_config_path() -> Option<PathBuf> {
    annotate_dir().map(|dir| dir.join("config.json"))
}

pub fn load_config_from(path: &Path) -> Config {
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .map(config_from_value)
        .unwrap_or_default()
}

fn config_from_value(value: serde_json::Value) -> Config {
    let serde_json::Value::Object(map) = value else {
        return Config::default();
    };
    if let Ok(config) = serde_json::from_value(serde_json::Value::Object(map.clone())) {
        return config;
    }
    let mut kept = serde_json::Map::new();
    for (key, value) in map {
        kept.insert(key.clone(), value.clone());
        if let Err(error) =
            serde_json::from_value::<Config>(serde_json::Value::Object(kept.clone()))
        {
            kept.remove(&key);
            log_config_once(format!("config.json: ignoring \"{key}\": {error}"));
        }
    }
    serde_json::from_value(serde_json::Value::Object(kept)).unwrap_or_default()
}

pub fn set_config_value_in(path: &Path, key: &str, value: serde_json::Value) -> Result<()> {
    let mut config = fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .filter(serde_json::Value::is_object)
        .unwrap_or_else(|| serde_json::json!({}));
    match (value, config.as_object_mut()) {
        (serde_json::Value::Null, Some(map)) => {
            map.remove(key);
        }
        (value, _) => config[key] = value,
    }
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    let mut body = serde_json::to_vec_pretty(&config)?;
    body.push(b'\n');
    fs::write(&tmp, body)?;
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
    }
    fs::rename(&tmp, path).with_context(|| format!("Could not write {}", path.display()))
}

/// The video with its marks that `live_video.rs` writes during a recording, and its name until it is
/// whole.
pub const MARKED_VIDEO: &str = "marked.mp4";
pub const MARKED_VIDEO_PARTIAL: &str = "marked.partial.mp4";

pub const HEAVY_MEDIA: [&str; 6] = [
    "recording.mp4",
    MARKED_VIDEO,
    MARKED_VIDEO_PARTIAL,
    "audio.wav",
    "frames-full",
    "contact-sheet-full.png",
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    thread_local! {
        /// Manifests this thread read.
        pub(super) static MANIFESTS_READ: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "annotate-handoff-{}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn bundle(&self, name: &str, created: u64) -> PathBuf {
            let path = self.0.join(format!("{name}.scrawl"));
            fs::create_dir_all(path.join("frames")).unwrap();
            let keyframes: Vec<_> = [0, 1_900, 2_500, 4_000, 5_100, 6_000].into_iter().enumerate().map(|(index, t)| {
                let file = format!("frames/frame-{index:03}.png");
                fs::write(path.join(&file), b"fixture").unwrap();
                serde_json::json!({"index": index, "t": t, "reason": "initial", "file": file, "event": ""})
            }).collect();
            let bundle = serde_json::json!({
                "version": 1, "id": name, "createdAtMs": created, "durationMs": 7_000,
                "target": {"mode": "display", "displayId": 1,
                    "frame": {"x": 0.0, "y": 0.0, "width": 100.0, "height": 100.0, "scale": 1.0}},
                "transcript": {"source": "none", "text": "", "segments": []},
                "strokes": [], "marks": [], "events": [], "keyframes": keyframes,
                "contactSheet": "contact-sheet.png"
            });
            fs::write(
                path.join("scrawl.json"),
                serde_json::to_vec(&bundle).unwrap(),
            )
            .unwrap();
            path
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn resolves_directory_manifest_and_newest_capture() {
        let fixture = Fixture::new();
        let older = fixture.bundle("old", 100);
        let newer = fixture.bundle("new", 200);
        assert_eq!(
            resolve_bundle_dir(&older).unwrap(),
            (older.canonicalize().unwrap())
        );
        assert_eq!(
            resolve_bundle_dir(&older.join("scrawl.json")).unwrap(),
            (older.canonicalize().unwrap())
        );
        assert_eq!(
            newest_saved_bundle(&fixture.0).unwrap(),
            (newer.canonicalize().unwrap())
        );
        assert!(resolve_bundle_dir(&fixture.0).is_err());
        assert!(resolve_bundle_dir(&fixture.0.join("missing.scrawl")).is_err());
    }

    #[test]
    fn a_folder_without_a_manifest_is_never_the_latest_capture() {
        let fixture = Fixture::new();
        let saved = fixture.bundle("bespoke-1-a", 100);
        fs::create_dir_all(fixture.0.join("bespoke-2-b.scrawl")).unwrap();
        assert_eq!(
            newest_saved_bundle(&fixture.0).unwrap(),
            saved.canonicalize().unwrap()
        );
    }

    #[test]
    fn finds_a_capture_by_id_path_or_latest_and_never_outside_the_folder() {
        let fixture = Fixture::new();
        fixture.bundle("scrawl-1-a", 100);
        fixture.bundle("scrawl-2-b", 200);
        let id = |reference: &str| Capture::find(&fixture.0, reference).map(|c| c.id());

        assert_eq!(id("latest").unwrap(), "scrawl-2-b");
        assert_eq!(id("").unwrap(), "scrawl-2-b");
        assert_eq!(id("scrawl-1-a").unwrap(), "scrawl-1-a");
        assert_eq!(id("scrawl-1-a.scrawl").unwrap(), "scrawl-1-a");
        assert_eq!(
            id("/Users/someone/Library/Application Support/x/captures/scrawl-1-a.scrawl").unwrap(),
            "scrawl-1-a"
        );
        assert_eq!(
            id("/elsewhere/scrawl-1-a.scrawl/contact-sheet.png").unwrap(),
            "scrawl-1-a"
        );

        assert!(id("scrawl-9-z").is_err());
        assert!(id("..").is_err());
        assert!(id("../scrawl-1-a/../../etc").is_err());
        let outside = Fixture::new();
        let elsewhere = outside.bundle("scrawl-3-c", 300);
        assert!(id(&elsewhere.display().to_string()).is_err());
    }

    #[test]
    fn finds_the_newest_capture_by_its_folder_name() {
        let fixture = Fixture::new();
        fixture.bundle("scrawl-100-a", 100);
        fixture.bundle("bespoke-300-c", 300);
        fixture.bundle("bespoke-200-b", 200);
        fixture.bundle("notes", 900);

        let newest = Capture::newest(&fixture.0).unwrap();
        assert_eq!(newest.id(), "bespoke-300-c");
        assert_eq!(
            newest.finished().dir,
            fixture
                .0
                .join("bespoke-300-c.scrawl")
                .canonicalize()
                .unwrap()
        );
        assert!(Capture::newest(&fixture.0.join("missing")).is_none());
    }

    #[test]
    fn lists_recent_captures_newest_first() {
        let fixture = Fixture::new();
        fixture.bundle("scrawl-1-a", 100);
        fixture.bundle("scrawl-3-c", 300);
        fixture.bundle("scrawl-2-b", 200);
        fs::create_dir_all(fixture.0.join("broken.scrawl")).unwrap();

        let ids: Vec<_> = Capture::recent(&fixture.0, 2)
            .iter()
            .map(Capture::id)
            .collect();
        assert_eq!(ids, ["scrawl-3-c", "scrawl-2-b"]);
        assert!(Capture::recent(&fixture.0.join("missing"), 10).is_empty());
    }

    /// `Capture::recent` as it was when it read every manifest.
    fn recent_reading_all(captures: &Path, limit: usize) -> Vec<Capture> {
        let mut found: Vec<_> = fs::read_dir(captures)
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "scrawl"))
            .filter_map(|path| Capture::load(&path).ok())
            .collect();
        found.sort_by_key(|capture| std::cmp::Reverse(capture.bundle.created_at_ms));
        found.truncate(limit);
        found
    }

    /// `newest_saved_bundle` as it was when it read every manifest.
    fn newest_reading_all(captures: &Path) -> Result<PathBuf> {
        let mut candidates = Vec::new();
        for entry in fs::read_dir(captures)? {
            let path = entry?.path();
            if path.extension().is_some_and(|ext| ext == "scrawl")
                && path.is_dir()
                && let Ok(bytes) = fs::read(path.join("scrawl.json"))
                && let Ok(bundle) = serde_json::from_slice::<CaptureBundle>(&bytes)
            {
                candidates.push((bundle.created_at_ms, path));
            }
        }
        candidates.sort_unstable();
        let newest = candidates.pop().context("No .scrawl captures found")?.1;
        Ok(newest.canonicalize()?)
    }

    fn set_modified(dir: &Path, ms: u64) {
        fs::File::open(dir.join("scrawl.json"))
            .unwrap()
            .set_modified(UNIX_EPOCH + std::time::Duration::from_millis(ms))
            .unwrap();
    }

    fn dirs(captures: &[Capture]) -> Vec<&Path> {
        captures.iter().map(Capture::dir).collect()
    }

    struct Random(u64);
    impl Random {
        /// SplitMix64, below `end`.
        fn below(&mut self, end: u64) -> u64 {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            (z ^ (z >> 31)) % end
        }
    }

    /// Adds a capture whose name, clock, manifest and folder can each be odd.
    fn add_random_capture(fixture: &Fixture, elsewhere: &Fixture, random: &mut Random, i: usize) {
        use std::os::unix::fs::{PermissionsExt, symlink};
        const HOUR: u64 = 3_600_000;
        let started = 1_800_000_000_000 + random.below(400) * HOUR;
        let created = match random.below(8) {
            // A recording left on for days, or a Mac that slept through one.
            0 => started + random.below(200) * HOUR,
            // The clock moved back during the recording.
            1 => started - random.below(200) * HOUR,
            // The same time as others.
            2 => 1_800_000_000_000 + random.below(3) * 100 * HOUR,
            3 => random.below(3),
            _ => started + random.below(90_000),
        };
        let name = match random.below(8) {
            0 => format!("scrawl-{started}-{i}"),
            1 => format!("renamed by hand {i}"),
            2 => format!("bespoke-{started}-{i} copy"),
            3 => format!("bespoke-99999999999999999999999-{i}"),
            _ => format!("bespoke-{started}-{i}"),
        };
        let kind = random.below(24);
        let home = if kind < 3 { elsewhere } else { fixture };
        let dir = home.bundle(&name, created);
        let manifest = dir.join("scrawl.json");
        let text = fs::read_to_string(&manifest).unwrap();
        let mut value: serde_json::Value = serde_json::from_str(&text).unwrap();
        let in_order = format!(
            "{{\n  \"version\": 1,\n  \"id\": \"{name}\",\n  \"createdAtMs\": {created},\n  "
        );
        let in_order = text
            .replace(&format!("\"createdAtMs\":{created},"), "")
            .replace(&format!("\"id\":\"{name}\","), "")
            .replace("\"version\":1,", "")
            .replace(",\"version\":1", "")
            .replacen('{', &in_order, 1);
        let link = fixture.0.join(format!("{name}.scrawl"));
        let modified = match random.below(8) {
            // Transcribed again, or copied without its times.
            0 => created + random.below(300) * HOUR,
            1 => 1_900_000_000_000,
            // From an archive without times.
            2 => 0,
            // From one that rounds them down to two seconds.
            3 => created / 2_000 * 2_000,
            // The clock was corrected as the manifest was written.
            4 => created.saturating_sub(random.below(HOUR)),
            _ => created + random.below(2_000),
        };
        match kind {
            0 => symlink(&dir, link).unwrap(),
            1 => {
                let plain = elsewhere.0.join(format!("plain {i}"));
                fs::rename(&dir, &plain).unwrap();
                symlink(plain, link).unwrap();
            }
            2 => symlink(elsewhere.0.join("nowhere"), link).unwrap(),
            3 => fs::remove_file(manifest).unwrap(),
            4 => fs::write(manifest, "").unwrap(),
            5 => {
                let half = &in_order[..random.below(in_order.len() as u64) as usize];
                fs::write(manifest, half).unwrap();
            }
            6 => fs::write(manifest, format!("{in_order} trailing")).unwrap(),
            7 => {
                value["createdAtMs"] = serde_json::json!(created.to_string());
                fs::write(manifest, value.to_string()).unwrap();
            }
            8 => {
                value.as_object_mut().unwrap().remove("createdAtMs");
                fs::write(manifest, value.to_string()).unwrap();
            }
            9 => {
                value.as_object_mut().unwrap().remove("target");
                fs::write(manifest, value.to_string()).unwrap();
            }
            10 => {
                let twice = in_order.replacen('{', "{\"createdAtMs\": 5, ", 1);
                fs::write(manifest, twice).unwrap();
            }
            11 => {
                let nested = in_order.replacen('{', "{\"later\": {\"createdAtMs\": 5}, ", 1);
                fs::write(manifest, nested).unwrap();
            }
            12 => fs::set_permissions(manifest, fs::Permissions::from_mode(0o000)).unwrap(),
            13 => fs::set_permissions(dir, fs::Permissions::from_mode(0o000)).unwrap(),
            14 => {
                fs::remove_dir_all(&dir).unwrap();
                fs::write(dir, "a file").unwrap();
            }
            15 => fs::rename(&dir, dir.with_extension("scrawl.partial")).unwrap(),
            16 => fs::write(manifest, value.to_string()).unwrap(),
            _ => fs::write(manifest, in_order).unwrap(),
        }
        // The folders that are gone, moved or unreadable have no manifest to date.
        if let Ok(manifest) = fs::File::open(home.0.join(format!("{name}.scrawl/scrawl.json"))) {
            manifest
                .set_modified(UNIX_EPOCH + std::time::Duration::from_millis(modified))
                .unwrap();
        }
    }

    #[test]
    fn lists_what_reading_every_manifest_lists() {
        use std::os::unix::fs::PermissionsExt;
        let mut listed = 0;
        for seed in 0..60 {
            let mut random = Random(seed);
            let (fixture, elsewhere) = (Fixture::new(), Fixture::new());
            for i in 0..random.below(60) as usize {
                add_random_capture(&fixture, &elsewhere, &mut random, i);
            }
            for limit in [0, 1, 2, 10, 50, usize::MAX] {
                let expected = recent_reading_all(&fixture.0, limit);
                let found = Capture::recent(&fixture.0, limit);
                assert_eq!(dirs(&found), dirs(&expected), "seed {seed}, limit {limit}");
                listed += found.len();
            }
            assert_eq!(
                newest_saved_bundle(&fixture.0).ok(),
                newest_reading_all(&fixture.0).ok(),
                "seed {seed}"
            );
            for entry in fs::read_dir(&fixture.0).unwrap().flatten() {
                if entry.file_type().unwrap().is_dir() {
                    fs::set_permissions(entry.path(), fs::Permissions::from_mode(0o700)).unwrap();
                }
            }
        }
        assert!(listed > 1_000, "{listed}");
    }

    #[test]
    fn reads_only_the_manifests_that_could_be_among_the_newest() {
        const HOUR: u64 = 3_600_000;
        let fixture = Fixture::new();
        for i in 1..=40 {
            let finished = i * 2 * HOUR;
            let dir = fixture.bundle(&format!("bespoke-{}-a", finished - 60_000), finished);
            set_modified(&dir, finished + 5);
        }
        let count = |list: &dyn Fn()| {
            MANIFESTS_READ.set(0);
            list();
            MANIFESTS_READ.get()
        };
        assert_eq!(count(&|| drop(Capture::recent(&fixture.0, 3))), 3);
        assert_eq!(count(&|| drop(newest_saved_bundle(&fixture.0))), 1);

        // A name without a time could be the newest, so its manifest has to say.
        fixture.bundle("renamed by hand", 100 * HOUR);
        assert_eq!(Capture::recent(&fixture.0, 1)[0].id(), "renamed by hand");
        assert_eq!(count(&|| drop(Capture::recent(&fixture.0, 3))), 3);
    }

    #[test]
    fn keeps_the_order_when_the_clock_steps_back_during_a_save() {
        const MINUTE: u64 = 60_000;
        let fixture = Fixture::new();
        let newest = fixture.bundle("bespoke-0-a", 50 * MINUTE);
        set_modified(&newest, 30 * MINUTE);
        let older = fixture.bundle(&format!("bespoke-{}-b", 35 * MINUTE), 40 * MINUTE);
        set_modified(&older, 40 * MINUTE);
        assert_eq!(Capture::recent(&fixture.0, 1)[0].id(), "bespoke-0-a");
        assert_eq!(
            newest_saved_bundle(&fixture.0).unwrap(),
            newest.canonicalize().unwrap()
        );
    }

    #[test]
    fn keeps_listing_while_captures_are_saved_and_deleted() {
        let fixture = Fixture::new();
        for i in 0..20 {
            fixture.bundle(&format!("bespoke-{i}-kept"), 1_000 + i * 10);
        }
        let done = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let mut i = 0;
                while !done.load(Ordering::Relaxed) {
                    let dir = fixture.bundle(&format!("bespoke-{i}-brief"), 1_000 + i % 300);
                    fs::remove_dir_all(dir).unwrap();
                    i += 1;
                }
            });
            for _ in 0..100 {
                let found = Capture::recent(&fixture.0, usize::MAX);
                let kept = found.iter().filter(|c| c.id().ends_with("kept")).count();
                let sorted = found.is_sorted_by_key(|c| std::cmp::Reverse(c.created_at_ms()));
                let ten = Capture::recent(&fixture.0, 10).len();
                if (kept, sorted, ten) != (20, true, 10) {
                    done.store(true, Ordering::Relaxed);
                    panic!("{kept} kept, sorted: {sorted}, {ten} of 10");
                }
            }
            done.store(true, Ordering::Relaxed);
        });
    }

    #[test]
    fn reads_keyframes_sheets_and_a_trimmed_manifest() {
        let fixture = Fixture::new();
        let dir = fixture.bundle("scrawl-1-a", 100);
        fs::write(dir.join("contact-sheet.png"), b"sheet").unwrap();
        let capture = Capture::find(&fixture.0, "scrawl-1-a").unwrap();

        assert!(
            capture
                .summary()
                .starts_with("[Bespoke annotation 0:07 · Display · scrawl-1-a]")
        );
        assert!(
            capture
                .contact_sheet(false)
                .unwrap()
                .ends_with("contact-sheet.png")
        );
        assert!(
            capture
                .contact_sheet(true)
                .unwrap()
                .ends_with("contact-sheet.png")
        );
        let (label, path) = capture.keyframe(3, true).unwrap();
        assert_eq!(label, "#3 (0:04)");
        assert!(path.ends_with("frames/frame-003.png"));
        assert!(
            capture
                .keyframe(9, false)
                .unwrap_err()
                .to_string()
                .contains("#0 to #5")
        );

        let mut manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.join("scrawl.json")).unwrap()).unwrap();
        manifest["cursor"] = serde_json::json!([[0, 0.5, 0.5]]);
        manifest["strokes"] =
            serde_json::json!([{"t0": 0, "t1": 1, "fw": 1, "fh": 1, "pts": [1, 2]}]);
        manifest["autocrop"] = serde_json::json!({
            "label": "Slack", "fullFrames": "frames-full",
            "fullContactSheet": "contact-sheet-full.png", "crops": []
        });
        fs::write(
            dir.join("scrawl.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        let capture = Capture::find(&fixture.0, "scrawl-1-a").unwrap();

        let trimmed: serde_json::Value =
            serde_json::from_str(&capture.manifest(&[]).unwrap()).unwrap();
        assert!(trimmed.get("cursor").is_none());
        assert_eq!(
            trimmed["strokes"],
            serde_json::json!([{"t0": 0, "t1": 1, "fw": 1, "fh": 1}])
        );
        let all: serde_json::Value =
            serde_json::from_str(&capture.manifest(&["cursor", "strokes"]).unwrap()).unwrap();
        assert_eq!(all["cursor"], manifest["cursor"]);
        assert_eq!(all["strokes"], manifest["strokes"]);

        assert!(
            capture
                .contact_sheet(true)
                .unwrap_err()
                .to_string()
                .contains("gone")
        );
        assert!(capture.keyframe(3, true).is_err());
        fs::create_dir_all(dir.join("frames-full")).unwrap();
        fs::write(dir.join("frames-full/frame-003.png"), b"full").unwrap();
        assert!(
            capture
                .keyframe(3, true)
                .unwrap()
                .1
                .ends_with("frames-full/frame-003.png")
        );
    }

    #[test]
    fn setting_a_value_keeps_the_other_keys() {
        let fixture = Fixture::new();
        let path = fixture.0.join("config.json");
        fs::write(&path, r#"{"other": "kept"}"#).unwrap();
        set_config_value_in(&path, "autocrop", serde_json::Value::Bool(false)).unwrap();
        let cfg = load_config_from(&path);
        assert_eq!(cfg.autocrop, Some(serde_json::Value::Bool(false)));
        let raw: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(raw["other"], "kept");
        set_config_value_in(&path, "autocrop", serde_json::Value::Null).unwrap();
        assert_eq!(load_config_from(&path).autocrop, None);
    }
}
