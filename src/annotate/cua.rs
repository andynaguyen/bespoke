//! Control Apps: an opt-in download of Cua Driver (https://github.com/trycua/cua), which reads,
//! clicks and types in other apps in the background. A coding agent uses it during a Collaborate
//! session, through the tools in `collaborate/control.rs`.
//!
//! `VERSION` is pinned, because a new release could change what the driver sends or allows. To
//! update it, change the version and both releases' hashes, then run the ignored tests in
//! `cua/driver.rs` with `BESPOKE_TEST_CUA=<path to cua-driver>`.

pub mod driver;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use futures_util::StreamExt as _;
use sha2::{Digest as _, Sha256};
use tokio::task::JoinHandle;

use crate::app_handle::AppHandle;
use crate::settings::{self, get_settings};

const VERSION: &str = "0.88.2";
#[cfg(target_arch = "aarch64")]
const RELEASE: Release = Release {
    platform: "darwin-arm64",
    archive: "b2e87d3e1b4a32b979f76921d0b0be7e481e11c4e4c5b5896c424345d90698d8",
    cdhash: "45096709ec253e6db25068975849779c22080498",
};
#[cfg(not(target_arch = "aarch64"))]
const RELEASE: Release = Release {
    platform: "darwin-x86_64",
    archive: "e941f47420143ead96a05ba0645806d6b791ceb13b650209b53534af46c08814",
    cdhash: "f1d933831a554cb32845f8a508dd0ef5f846f33b",
};
/// Cua AI, Inc.'s Developer ID.
const SIGNED_BY_CUA: &str = "anchor apple generic and identifier \"cua-driver\" and \
     certificate leaf[subject.OU] = \"YCK386LBJ7\"";
const BINARY: &str = "cua-driver";
const MAX_ARCHIVE: usize = 64 << 20;
const STALLED: Duration = Duration::from_secs(60);

struct Release {
    platform: &'static str,
    /// The archive's SHA-256.
    archive: &'static str,
    /// The driver's CDHash, from `codesign -dvvv cua-driver`.
    cdhash: &'static str,
}

/// Held while the driver's files are written or deleted. Turning Control Apps off can't stop an
/// unpacking that has begun, so it waits for it.
static FILES: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Off,
    /// The percentage so far.
    Downloading(u8),
    Ready,
    Failed(String),
}

static STATUS: parking_lot::Mutex<Status> = parking_lot::Mutex::new(Status::Off);

pub fn status() -> Status {
    STATUS.lock().clone()
}

pub fn set_enabled(app: AppHandle, enabled: bool) -> Result<(), String> {
    settings::update(&app, |settings| settings.annotate_control_apps = enabled);
    sync(&app);
    Ok(())
}

/// Downloads the driver when Control Apps is on and this version isn't here yet. Deletes it when
/// it's off.
pub fn sync(app: &AppHandle) {
    static SETUP: OnceLock<tokio::sync::Mutex<Option<JoinHandle<()>>>> = OnceLock::new();
    let app = app.clone();
    crate::runtime::spawn(async move {
        let mut setup = SETUP.get_or_init(Default::default).lock().await;
        if let Some(task) = setup.take() {
            task.abort();
            let _ = task.await;
        }
        let Some(folder) = folder(&app) else {
            return;
        };
        if !get_settings(&app).annotate_control_apps {
            *STATUS.lock() = Status::Off;
            crate::annotate::collaborate::control::stop().await;
            let removed = crate::runtime::spawn_blocking(move || {
                let _files = FILES.lock();
                std::fs::remove_dir_all(&folder)
            });
            if let Ok(Err(error)) = removed.await
                && error.kind() != std::io::ErrorKind::NotFound
            {
                log::warn!("Couldn't delete Cua Driver: {error}");
            }
            return;
        }
        if binary_in(&folder).is_file() {
            *STATUS.lock() = Status::Ready;
            return;
        }
        *STATUS.lock() = Status::Downloading(0);
        *setup = Some(crate::runtime::spawn(async move {
            *STATUS.lock() = match install(folder).await {
                Ok(()) => {
                    log::info!("Cua Driver {VERSION} is ready");
                    Status::Ready
                }
                Err(error) => {
                    log::warn!("Cua Driver didn't install: {error:#}");
                    Status::Failed(format!("{error:#}"))
                }
            };
        }));
    });
}

/// The driver to run and the folder for its state, once Control Apps is on and downloaded.
pub fn ready() -> Option<(PathBuf, PathBuf)> {
    if status() != Status::Ready {
        return None;
    }
    let folder = folder(AppHandle::try_global()?)?;
    Some((binary_in(&folder), folder.join("state")))
}

fn folder(app: &AppHandle) -> Option<PathBuf> {
    Some(crate::annotate::data_dir(app)?.join("cua"))
}

fn binary_in(folder: &Path) -> PathBuf {
    folder.join(VERSION).join(BINARY)
}

async fn install(folder: PathBuf) -> Result<()> {
    let platform = RELEASE.platform;
    let url = format!(
        "https://github.com/trycua/cua/releases/download/cua-driver-rs-v{VERSION}/\
         cua-driver-rs-{VERSION}-{platform}-binary.tar.gz"
    );
    let archive = download(&url).await?;
    crate::runtime::spawn_blocking(move || unpack(&archive, RELEASE.archive, &folder)).await?
}

async fn download(url: &str) -> Result<Vec<u8>> {
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(STALLED)
        .build()?;
    let response = client
        .get(url)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .context("The download failed")?;
    let total = response.content_length().filter(|total| *total > 0);
    let mut archive = Vec::new();
    let mut chunks = response.bytes_stream();
    while let Some(chunk) = chunks.next().await {
        archive.extend_from_slice(&chunk.context("The download stopped")?);
        ensure!(archive.len() <= MAX_ARCHIVE, "The download is too large");
        if let Some(total) = total {
            let percent = (archive.len() as u64 * 100 / total).min(100) as u8;
            *STATUS.lock() = Status::Downloading(percent);
        }
    }
    Ok(archive)
}

/// Checks the archive, then puts its driver in `folder` in one move, so a driver that's there is
/// always whole.
fn unpack(archive: &[u8], sha256: &str, folder: &Path) -> Result<()> {
    ensure!(
        format!("{:x}", Sha256::digest(archive)) == sha256,
        "The download doesn't match its checksum"
    );
    let _files = FILES.lock();
    let staging = folder.join(".new");
    if staging.exists() {
        std::fs::remove_dir_all(&staging)?;
    }
    std::fs::create_dir_all(&staging)?;
    let mut tar = Command::new("/usr/bin/tar")
        .args(["-xzf", "-", "-C"])
        .arg(&staging)
        .arg(BINARY)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("Couldn't start tar")?;
    if let Some(mut stdin) = tar.stdin.take() {
        // tar stops reading once it has the driver, so a broken pipe is fine. Its status tells.
        let _ = stdin.write_all(archive);
    }
    ensure!(tar.wait()?.success(), "Couldn't unpack the download");
    check_signature(&staging.join(BINARY))?;

    for old in std::fs::read_dir(folder)?.flatten() {
        let name = old.file_name();
        if old.path() != staging && name != "state" {
            let _ = std::fs::remove_dir_all(old.path());
        }
    }
    std::fs::rename(&staging, folder.join(VERSION)).context("Couldn't save Cua Driver")
}

/// Refuses a driver that isn't the pinned release, signed by Cua. It runs with Bespoke's
/// permissions from a folder other programs can write to, so each launch checks it.
pub fn check_signature(binary: &Path) -> Result<()> {
    let pinned = format!("-R={SIGNED_BY_CUA} and cdhash H\"{}\"", RELEASE.cdhash);
    let out = Command::new("/usr/bin/codesign")
        .args(["--verify", "--strict", &pinned])
        .arg(binary)
        .stdin(Stdio::null())
        .output()
        .context("Couldn't check Cua Driver's signature")?;
    if !out.status.success() {
        bail!(
            "This isn't the Cua Driver that Bespoke downloaded. Turn Control Apps off and on to \
             download it again. {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A gzipped tar with `contents` as its `cua-driver`.
    fn archive(contents: &[u8]) -> Vec<u8> {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(BINARY), contents).unwrap();
        Command::new("/usr/bin/tar")
            .args(["-czf", "-", "-C"])
            .arg(dir.path())
            .arg(BINARY)
            .output()
            .unwrap()
            .stdout
    }

    #[test]
    fn a_download_that_changed_is_refused() {
        let folder = tempfile::tempdir().unwrap();
        let error = unpack(b"not it", RELEASE.archive, folder.path()).unwrap_err();
        assert!(error.to_string().contains("checksum"), "{error}");
        assert!(!binary_in(folder.path()).exists());
    }

    #[test]
    fn a_driver_cua_did_not_sign_is_refused() {
        // Signed by Apple, so valid, and still not Cua's.
        let archive = archive(&std::fs::read("/usr/bin/true").unwrap());
        let sha256 = format!("{:x}", Sha256::digest(&archive));
        let folder = tempfile::tempdir().unwrap();
        let error = unpack(&archive, &sha256, folder.path()).unwrap_err();
        assert!(
            error.to_string().contains("isn't the Cua Driver"),
            "{error}"
        );
        assert!(!binary_in(folder.path()).exists());
    }

    /// Downloads the pinned release for this Mac.
    #[tokio::test]
    #[ignore = "downloads 17 MB"]
    async fn the_pinned_release_installs() {
        let folder = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(folder.path().join("0.1.0")).unwrap();
        install(folder.path().to_owned()).await.unwrap();
        check_signature(&binary_in(folder.path())).unwrap();
        assert!(!folder.path().join("0.1.0").exists());
    }
}
