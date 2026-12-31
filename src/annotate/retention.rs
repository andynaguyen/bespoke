use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::annotate::capture::annotate_log;
use crate::annotate::collaborate::sessions;
use crate::app_handle::AppHandle;
use crate::settings::{KeepSessions, get_settings};

pub const PINNED: &str = ".pinned";
pub const MEDIA_CLEANED: &str = ".media-cleaned";

const DAY_MS: u64 = 24 * 60 * 60 * 1000;
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Policy {
    pub media_days: Option<u32>,
    pub bundle_days: Option<u32>,
}

impl Default for Policy {
    fn default() -> Self {
        Preset::Week.policy()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preset {
    Week,
    Month,
    Forever,
}

impl Preset {
    pub const ALL: [Self; 3] = [Self::Week, Self::Month, Self::Forever];

    pub fn policy(self) -> Policy {
        let (media_days, bundle_days) = match self {
            Self::Week => (Some(7), Some(30)),
            Self::Month => (Some(30), Some(90)),
            Self::Forever => (None, None),
        };
        Policy {
            media_days,
            bundle_days,
        }
    }
}

impl Policy {
    pub fn preset(&self) -> Option<Preset> {
        Preset::ALL.into_iter().find(|p| p.policy() == *self)
    }

    pub fn load() -> Self {
        crate::annotate::handoff::default_config_path()
            .map(|path| Self::load_from(&path))
            .unwrap_or_default()
    }

    pub fn load_from(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            .and_then(|config| config.get("retention").cloned())
            .and_then(|value| serde_json::from_value(value).ok())
            .unwrap_or_default()
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        crate::annotate::handoff::set_config_value_in(
            path,
            "retention",
            serde_json::to_value(self)?,
        )
    }
}

fn sessions_policy(keep: KeepSessions, captures: Policy) -> Policy {
    let whole_session = |days| Policy {
        media_days: days,
        bundle_days: days,
    };
    match keep {
        KeepSessions::LikeCaptures => captures,
        KeepSessions::Week => whole_session(Some(7)),
        KeepSessions::Month => whole_session(Some(30)),
        KeepSessions::Forever => whole_session(None),
    }
}

/// Saves `preset` as the retention policy in `config.json` and starts a pass with it.
pub fn set_preset(preset: Preset) {
    let saved = crate::annotate::handoff::default_config_path()
        .ok_or_else(|| anyhow::anyhow!("No config.json"))
        .and_then(|path| preset.policy().save_to(&path));
    if let Err(error) = saved {
        annotate_log(format!("Saving retention failed: {error:#}"));
    }
    nudge();
}

static BUSY: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());
static RECORDING: AtomicUsize = AtomicUsize::new(0);

pub struct Claim(PathBuf);

pub fn claim(dir: &Path) -> Option<Claim> {
    let key = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    let inserted = BUSY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key.clone());
    inserted.then(|| Claim(key))
}

fn is_claimed(dir: &Path) -> bool {
    let key = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    BUSY.lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(&key)
}

impl Drop for Claim {
    fn drop(&mut self) {
        BUSY.lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
    }
}

pub struct Recording(());

impl Recording {
    pub fn start() -> Self {
        RECORDING.fetch_add(1, Ordering::AcqRel);
        Self(())
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        RECORDING.fetch_sub(1, Ordering::AcqRel);
    }
}

fn recording() -> bool {
    RECORDING.load(Ordering::Acquire) > 0
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    created_at_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    TrashMedia {
        bundle: PathBuf,
        items: Vec<PathBuf>,
    },
    TrashBundle(PathBuf),
}

fn modified_ago(path: &Path, now: SystemTime) -> Option<Duration> {
    let modified = path.metadata().ok()?.modified().ok()?;
    Some(now.duration_since(modified).unwrap_or_default())
}

fn changed_ago(path: &Path, now: SystemTime) -> Option<Duration> {
    use std::os::unix::fs::MetadataExt;
    let meta = path.metadata().ok()?;
    let changed = UNIX_EPOCH + Duration::new(meta.ctime().max(0) as u64, meta.ctime_nsec() as u32);
    Some(now.duration_since(changed).unwrap_or_default())
}

fn created_ms(dir: &Path, manifest: &Manifest) -> Option<u64> {
    manifest
        .created_at_ms
        .or_else(|| crate::annotate::handoff::created_ms_in_name(dir))
}

struct Kept {
    extension: &'static str,
    manifest: &'static str,
    trashed_first: &'static [&'static str],
}

const CAPTURES: Kept = Kept {
    extension: "scrawl",
    manifest: "scrawl.json",
    trashed_first: &crate::annotate::handoff::HEAVY_MEDIA,
};

const SESSIONS: Kept = Kept {
    extension: sessions::EXTENSION,
    manifest: sessions::MANIFEST,
    trashed_first: &sessions::PIXELS,
};

fn plan(kept: &Kept, folder: &Path, policy: &Policy, now: SystemTime) -> Vec<Action> {
    let now_ms = now
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut bundles: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|ext| ext == kept.extension) && p.is_dir())
        .collect();
    bundles.sort();
    let mut actions = Vec::new();
    for dir in bundles {
        if dir.join(PINNED).exists() || is_claimed(&dir) {
            continue;
        }
        let manifest: Manifest = std::fs::read(dir.join(kept.manifest))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let Some(created) = created_ms(&dir, &manifest).or_else(|| {
            let ago = modified_ago(&dir, now)?;
            Some(now_ms.saturating_sub(ago.as_millis() as u64))
        }) else {
            continue;
        };
        let age_ms = now_ms.saturating_sub(created);
        let unchanged_ms = changed_ago(&dir, now).map_or(0, |ago| ago.as_millis() as u64);
        if age_ms < DAY_MS || unchanged_ms < DAY_MS {
            continue;
        }
        let due = |days: Option<u32>| days.is_some_and(|d| age_ms >= u64::from(d.max(1)) * DAY_MS);
        if due(policy.bundle_days) {
            actions.push(Action::TrashBundle(dir));
            continue;
        }
        if due(policy.media_days) {
            let items: Vec<PathBuf> = kept
                .trashed_first
                .iter()
                .map(|rel| dir.join(rel))
                .filter(|p| p.exists())
                .collect();
            if !items.is_empty() {
                actions.push(Action::TrashMedia { bundle: dir, items });
            }
        }
    }
    actions
}

pub type Trasher<'a> = &'a dyn Fn(&Path) -> Result<()>;

pub fn trash(path: &Path) -> Result<()> {
    let output = Command::new("/usr/bin/trash")
        .arg(path)
        .output()
        .context("Could not run /usr/bin/trash")?;
    ensure!(
        output.status.success() && !path.exists(),
        "Could not move {} to the Trash: {}",
        path.display(),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}

pub fn size_of(path: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.is_dir() {
        std::fs::read_dir(path)
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .map(|e| size_of(&e.path()))
                    .sum()
            })
            .unwrap_or(0)
    } else {
        meta.len()
    }
}

/// The captures folder's size on disk, formatted by `format_bytes`.
pub fn captures_folder_size() -> String {
    let size = crate::annotate::handoff::default_captures_dir().map_or(0, |dir| size_of(&dir));
    format_bytes(size)
}

pub fn format_bytes(bytes: u64) -> String {
    const MB: f64 = 1_000_000.0;
    let mb = bytes as f64 / MB;
    if mb >= 1000.0 {
        format!("{:.1} GB", mb / 1000.0)
    } else {
        format!("{mb:.0} MB")
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub media_trashed: usize,
    pub bundles_trashed: usize,
    pub freed: u64,
    pub errors: usize,
}

fn trash_media(bundle: &Path, items: &[PathBuf], days: u32, trasher: Trasher) -> Result<u64> {
    let name = bundle
        .file_stem()
        .context("Bundle has no name")?
        .to_string_lossy();
    let staging_root = bundle
        .parent()
        .context("Bundle has no parent")?
        .join(".trash-staging");
    let staging = staging_root.join(format!("{name} media"));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging)?;
    let mut freed = 0;
    let mut moved = Vec::new();
    for item in items {
        let Some(file) = item.file_name() else {
            continue;
        };
        freed += size_of(item);
        std::fs::rename(item, staging.join(file))?;
        moved.push(file.to_string_lossy().into_owned());
    }
    let note = serde_json::json!({
        "cleanedAtMs": crate::annotate::bundle::now_epoch_ms(),
        "afterDays": days,
        "trashed": moved,
    });
    std::fs::write(
        bundle.join(MEDIA_CLEANED),
        serde_json::to_vec_pretty(&note)?,
    )?;
    trasher(&staging)?;
    let _ = std::fs::remove_dir(&staging_root);
    Ok(freed)
}

pub fn apply(actions: &[Action], policy: &Policy, trasher: Trasher) -> Report {
    let mut report = Report::default();
    for action in actions {
        let bundle = match action {
            Action::TrashMedia { bundle, .. } | Action::TrashBundle(bundle) => bundle,
        };
        let Some(_claim) = claim(bundle) else {
            continue;
        };
        if bundle.join(PINNED).exists() {
            continue;
        }
        let result = match action {
            Action::TrashMedia { bundle, items } => {
                trash_media(bundle, items, policy.media_days.unwrap_or(0), trasher).map(|freed| {
                    report.media_trashed += 1;
                    report.freed += freed;
                })
            }
            Action::TrashBundle(bundle) => {
                let size = size_of(bundle);
                trasher(bundle).map(|()| {
                    report.bundles_trashed += 1;
                    report.freed += size;
                })
            }
        };
        if let Err(error) = result {
            report.errors += 1;
            annotate_log(format!("retention: {}: {error:#}", bundle.display()));
        }
    }
    report
}

fn sweep_leftovers(folder: &Path, now: SystemTime) {
    let path = folder.join(".trash-staging");
    if modified_ago(&path, now).is_some_and(|ago| ago > Duration::from_secs(6 * 3600)) {
        let _ = std::fs::remove_dir_all(&path);
    }
}

fn run_pass(kept: &Kept, folder: &Path, policy: &Policy) -> Vec<Action> {
    let now = SystemTime::now();
    let actions = plan(kept, folder, policy, now);
    sweep_leftovers(folder, now);
    let report = apply(&actions, policy, &trash);
    if report != Report::default() {
        annotate_log(format!(
            "retention: media of {} bundle(s) and {} whole bundle(s) to the Trash, {} freed, {} error(s)",
            report.media_trashed,
            report.bundles_trashed,
            format_bytes(report.freed),
            report.errors
        ));
    }
    actions
}

static WORKER: std::sync::OnceLock<flume::Sender<()>> = std::sync::OnceLock::new();

fn lower_priority() {
    // SAFETY: only changes the calling thread's scheduling class.
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_UTILITY, 0);
    }
}

pub fn start() {
    let (sender, receiver) = flume::unbounded();
    if WORKER.set(sender).is_err() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("annotate-retention".into())
        .spawn(move || worker(&receiver));
}

pub fn nudge() {
    if let Some(worker) = WORKER.get() {
        let _ = worker.send(());
    }
}

fn worker(jobs: &flume::Receiver<()>) {
    lower_priority();
    let Some(captures) = crate::annotate::handoff::default_captures_dir() else {
        return;
    };
    let mut next_pass = Instant::now() + Duration::from_secs(90);
    let mut last_pass: Option<SystemTime> = None;
    loop {
        let wait = next_pass
            .saturating_duration_since(Instant::now())
            .min(Duration::from_secs(3600));
        match jobs.recv_timeout(wait) {
            Ok(()) => next_pass = Instant::now() + Duration::from_secs(5),
            Err(flume::RecvTimeoutError::Timeout) => {}
            Err(flume::RecvTimeoutError::Disconnected) => return,
        }
        let day_passed = last_pass.is_none_or(|at| {
            SystemTime::now().duration_since(at).unwrap_or_default()
                >= Duration::from_secs(24 * 3600)
        });
        if Instant::now() >= next_pass || (last_pass.is_some() && day_passed) {
            if recording() {
                next_pass = Instant::now() + Duration::from_secs(60);
                continue;
            }
            let policy = Policy::load();
            let actions = run_pass(&CAPTURES, &captures, &policy);
            if let Some(folder) = sessions::folder() {
                let keep = AppHandle::try_global()
                    .map(|app| get_settings(app).collaborate_keep_sessions)
                    .unwrap_or_default();
                run_pass(&SESSIONS, &folder, &sessions_policy(keep, policy));
            }
            annotate_log(format!(
                "retention: pass over {} ({} action(s), policy {:?}/{:?} days), {} now",
                captures.display(),
                actions.len(),
                policy.media_days,
                policy.bundle_days,
                format_bytes(size_of(&captures)),
            ));
            last_pass = Some(SystemTime::now());
            next_pass = Instant::now() + Duration::from_secs(24 * 3600);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sessions_follow_captures_until_they_get_their_own_time() {
        let captures = Preset::Month.policy();
        let days = |keep| {
            let policy = sessions_policy(keep, captures);
            (policy.media_days, policy.bundle_days)
        };
        assert_eq!(days(KeepSessions::LikeCaptures), (Some(30), Some(90)));
        assert_eq!(days(KeepSessions::Week), (Some(7), Some(7)));
        assert_eq!(days(KeepSessions::Forever), (None, None));
    }

    fn later() -> SystemTime {
        SystemTime::now() + Duration::from_secs(25 * 3600)
    }

    fn ms(time: SystemTime) -> u64 {
        time.duration_since(UNIX_EPOCH).unwrap().as_millis() as u64
    }

    fn bundle(captures: &Path, name: &str, days: f64) -> PathBuf {
        let dir = captures.join(format!("{name}.scrawl"));
        std::fs::create_dir_all(dir.join("frames")).unwrap();
        let created = ms(later()) - (days * DAY_MS as f64) as u64;
        let manifest = serde_json::json!({
            "version": 1,
            "id": name,
            "createdAtMs": created,
            "durationMs": 10_000,
            "video": "recording.mp4",
        });
        std::fs::write(dir.join("scrawl.json"), manifest.to_string()).unwrap();
        std::fs::write(dir.join("summary.md"), "summary").unwrap();
        std::fs::write(dir.join("contact-sheet.png"), "png").unwrap();
        std::fs::write(dir.join("frames/frame-01.png"), "png").unwrap();
        std::fs::write(dir.join("recording.mp4"), vec![0u8; 25_000_000]).unwrap();
        std::fs::write(dir.join("audio.wav"), vec![0u8; 100]).unwrap();
        dir
    }

    fn planned(captures: &Path, policy: &Policy) -> Vec<Action> {
        plan(&CAPTURES, captures, policy, later())
    }

    #[test]
    fn policy_reads_presets_and_nulls() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.json");
        assert_eq!(Policy::load_from(&path), Preset::Week.policy());
        std::fs::write(&path, r#"{"retention":{"mediaDays":null}}"#).unwrap();
        let loaded = Policy::load_from(&path);
        assert_eq!(
            loaded,
            Policy {
                media_days: None,
                bundle_days: Some(30)
            }
        );
        assert_eq!(loaded.preset(), None);
        Preset::Forever.policy().save_to(&path).unwrap();
        assert_eq!(Policy::load_from(&path).preset(), Some(Preset::Forever));
        Preset::Month.policy().save_to(&path).unwrap();
        assert_eq!(
            Policy::load_from(&path),
            Policy {
                media_days: Some(30),
                bundle_days: Some(90)
            }
        );
    }

    #[test]
    fn old_media_and_older_bundles_are_planned_for_the_trash() {
        let tmp = tempfile::tempdir().unwrap();
        bundle(tmp.path(), "scrawl-fresh", 0.5);
        bundle(tmp.path(), "scrawl-week", 3.0);
        let old = bundle(tmp.path(), "scrawl-old", 8.0);
        std::fs::create_dir_all(old.join("frames-full")).unwrap();
        let ancient = bundle(tmp.path(), "scrawl-ancient", 31.0);
        assert_eq!(
            planned(tmp.path(), &Policy::default()),
            vec![
                Action::TrashBundle(ancient),
                Action::TrashMedia {
                    bundle: old.clone(),
                    items: vec![
                        old.join("recording.mp4"),
                        old.join("audio.wav"),
                        old.join("frames-full")
                    ],
                },
            ]
        );
        assert!(planned(tmp.path(), &Preset::Forever.policy()).is_empty());
        let short = Policy {
            media_days: Some(0),
            bundle_days: None,
        };
        assert_eq!(planned(tmp.path(), &short).len(), 3);
    }

    #[test]
    fn pinned_and_busy_bundles_are_left_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let pinned = bundle(tmp.path(), "scrawl-pinned", 40.0);
        std::fs::write(pinned.join(PINNED), "").unwrap();
        let busy = bundle(tmp.path(), "scrawl-busy", 40.0);
        let held = claim(&busy).unwrap();
        assert!(claim(&busy).is_none(), "one claim at a time");
        assert!(planned(tmp.path(), &Policy::default()).is_empty());
        drop(held);
        assert_eq!(
            planned(tmp.path(), &Policy::default()),
            vec![Action::TrashBundle(busy)]
        );
    }

    #[test]
    fn recently_changed_folders_wait_a_day() {
        let tmp = tempfile::tempdir().unwrap();
        let arrived = bundle(tmp.path(), "scrawl-arrived", 40.0);
        let today = later() - Duration::from_secs(24 * 3600);
        assert!(plan(&CAPTURES, tmp.path(), &Policy::default(), today).is_empty());
        assert_eq!(
            planned(tmp.path(), &Policy::default()),
            vec![Action::TrashBundle(arrived)]
        );
    }

    #[test]
    fn applying_moves_media_as_one_folder_and_keeps_the_prompt() {
        let tmp = tempfile::tempdir().unwrap();
        let captures = tmp.path().join("captures");
        let trash_dir = tmp.path().join("Trash");
        std::fs::create_dir_all(&trash_dir).unwrap();
        let old = bundle(&captures, "scrawl-old", 8.0);
        let ancient = bundle(&captures, "scrawl-ancient", 31.0);
        let fake_trash = |path: &Path| -> Result<()> {
            std::fs::rename(path, trash_dir.join(path.file_name().unwrap()))?;
            Ok(())
        };
        let actions = planned(&captures, &Policy::default());
        assert_eq!(actions.len(), 2);
        let report = apply(&actions, &Policy::default(), &fake_trash);
        assert_eq!(
            (report.media_trashed, report.bundles_trashed, report.errors),
            (1, 1, 0)
        );
        assert!(report.freed > 25_000_000);
        assert!(!ancient.exists());
        assert!(
            trash_dir
                .join("scrawl-ancient.scrawl/scrawl.json")
                .is_file()
        );
        let media = trash_dir.join("scrawl-old media");
        assert!(media.join("recording.mp4").is_file() && media.join("audio.wav").is_file());
        for kept in [
            "scrawl.json",
            "summary.md",
            "contact-sheet.png",
            "frames/frame-01.png",
        ] {
            assert!(old.join(kept).is_file(), "{kept} kept");
        }
        assert!(!old.join("recording.mp4").exists());
        assert!(!captures.join(".trash-staging").exists());
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(old.join("scrawl.json")).unwrap()).unwrap();
        assert_eq!(
            manifest["video"], "recording.mp4",
            "the manifest is left as it was"
        );
        let next_week = later() + Duration::from_secs(2 * 24 * 3600);
        assert!(plan(&CAPTURES, &captures, &Policy::default(), next_week).is_empty());
    }

    #[test]
    fn sessions_lose_their_pictures_before_their_words() {
        let tmp = tempfile::tempdir().unwrap();
        let session = |name: &str, days: f64| {
            let dir = tmp.path().join(format!("{name}.session"));
            std::fs::create_dir_all(dir.join("pictures")).unwrap();
            std::fs::write(dir.join("thumbnail.png"), "png").unwrap();
            let created = ms(later()) - (days * DAY_MS as f64) as u64;
            let manifest = serde_json::json!({"createdAtMs": created});
            std::fs::write(dir.join("session.json"), manifest.to_string()).unwrap();
            dir
        };
        session("fresh", 3.0);
        let old = session("old", 8.0);
        let ancient = session("ancient", 31.0);
        bundle(tmp.path(), "scrawl-elsewhere", 40.0);
        assert_eq!(
            plan(&SESSIONS, tmp.path(), &Policy::default(), later()),
            vec![
                Action::TrashBundle(ancient),
                Action::TrashMedia {
                    items: vec![old.join("pictures"), old.join("thumbnail.png")],
                    bundle: old,
                },
            ]
        );
    }

    #[test]
    fn sizes_read_plainly() {
        assert_eq!(format_bytes(72_247_194), "72 MB");
        assert_eq!(format_bytes(2_512_000_000), "2.5 GB");
    }
}
