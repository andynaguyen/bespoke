mod picture;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

pub use self::picture::{Photo, Picture, PictureTaker, photograph, picture_caption};
use super::HUB;
use super::compose::Said;
use crate::annotate::bundle::now_epoch_ms;
use crate::annotate::model::TargetInfo;
use crate::annotate::render::encode_png;
use crate::annotate::{handoff, retention, thumbnail};
use crate::settings::AgentColor;

pub const EXTENSION: &str = "session";
pub const MANIFEST: &str = "session.json";
pub const PIXELS: [&str; 2] = [PICTURES, thumbnail::FILE];

const PICTURES: &str = "pictures";

const VERSION: u32 = 1;

/// A box as fractions of a picture: `[x, y, width, height]`.
pub type PictureBox = [f32; 4];

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Session {
    pub version: u32,
    pub title: String,
    pub agent: String,
    pub created_at_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    pub steps: Vec<Step>,
}

/// One caption and what the user answered while it was up. Step 0 holds what they said before the
/// first caption.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Step {
    pub number: usize,
    pub caption: String,
    pub shots: Vec<Shot>,
    pub replies: Vec<Reply>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Shot {
    pub file: String,
    pub width: u32,
    pub height: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ring: Option<PictureBox>,
    pub ring_color: AgentColor,
    pub pins: Vec<Pin>,
}

/// Where a mark's number goes on its picture, as fractions from the top left.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Pin {
    pub mark: usize,
    pub at: [f32; 2],
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Reply {
    pub text: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub untranscribed: bool,
    pub marks: Vec<Mark>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Mark {
    pub number: usize,
    pub description: String,
}

impl Reply {
    pub fn new(said: &Said, untranscribed: bool) -> Self {
        Self {
            text: said.text_with_session_numbers.clone(),
            untranscribed,
            marks: said
                .marks
                .iter()
                .map(|mark| Mark {
                    number: mark.number,
                    description: mark.description.clone(),
                })
                .collect(),
        }
    }
}

impl Session {
    pub fn marks(&self) -> usize {
        self.replies().map(|reply| reply.marks.len()).sum()
    }

    fn replies(&self) -> impl Iterator<Item = &Reply> {
        self.steps.iter().flat_map(|step| &step.replies)
    }

    fn cover(&self) -> Option<&Shot> {
        let shots = || self.steps.iter().flat_map(|step| &step.shots);
        shots()
            .rfind(|shot| !shot.pins.is_empty())
            .or_else(|| shots().next_back())
    }

    fn step(&mut self, number: usize) -> &mut Step {
        let at = match self.steps.binary_search_by_key(&number, |step| step.number) {
            Ok(at) => at,
            Err(at) => {
                self.steps.insert(
                    at,
                    Step {
                        number,
                        ..Step::default()
                    },
                );
                at
            }
        };
        &mut self.steps[at]
    }
}

pub enum Event {
    Caption { number: usize, text: String },
    Pictured { number: usize, picture: Picture },
    Replied { number: usize, reply: Reply },
    Ended { duration_ms: u64 },
    Flush(flume::Sender<()>),
}

#[derive(Clone)]
pub struct Log {
    events: flume::Sender<Event>,
    pub display: Arc<TargetInfo>,
}

impl Log {
    pub fn send(&self, event: Event) {
        let _ = self.events.send(event);
    }

    /// Waits until everything sent so far is on disk, or `limit` passes.
    pub fn flush(&self, limit: Duration) {
        let (done, flushed) = flume::bounded(1);
        self.send(Event::Flush(done));
        let _ = flushed.recv_timeout(limit);
    }

    #[cfg(test)]
    pub fn for_test() -> (Self, flume::Receiver<Event>) {
        let (events, sent) = flume::unbounded();
        let frame = crate::annotate::model::TargetFrame {
            x: 0.0,
            y: 0.0,
            width: 1_000.0,
            height: 500.0,
            scale: 1.0,
        };
        let display = TargetInfo {
            mode: crate::annotate::model::CaptureMode::Display,
            app: None,
            bundle_id: None,
            window_title: None,
            window_id: None,
            display_id: 1,
            frame,
        };
        let display = Arc::new(display);
        (Self { events, display }, sent)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Saved {
    pub dir: PathBuf,
    pub session: Session,
}

impl Saved {
    pub fn load(dir: &Path) -> Result<Self> {
        let path = dir.join(MANIFEST);
        let bytes =
            std::fs::read(&path).with_context(|| format!("Could not read {}", path.display()))?;
        Ok(Self {
            dir: dir.to_path_buf(),
            session: serde_json::from_slice(&bytes)
                .with_context(|| format!("Could not parse {}", path.display()))?,
        })
    }

    pub fn picture(&self, shot: &Shot) -> Option<PathBuf> {
        Some(self.dir.join(PICTURES).join(&shot.file)).filter(|path| path.is_file())
    }

    fn pictures_showing_marks_of(&self, replies: &[Reply]) -> Vec<PathBuf> {
        let marks: Vec<usize> = replies
            .iter()
            .flat_map(|reply| reply.marks.iter().map(|mark| mark.number))
            .collect();
        self.session
            .steps
            .iter()
            .flat_map(|step| &step.shots)
            .filter(|shot| shot.pins.iter().any(|pin| marks.contains(&pin.mark)))
            .filter_map(|shot| self.picture(shot))
            .collect()
    }

    pub fn for_agent(&self) -> String {
        let session = &self.session;
        let mut out = format!(
            "Bespoke Collaborate session \"{}\" with {}. What I said on each caption you showed:\n",
            session.title, session.agent
        );
        for step in session.steps.iter().filter(|step| !step.replies.is_empty()) {
            out.push_str(&match step.number {
                0 => "\nBefore the first caption:\n".to_owned(),
                number => format!("\nCaption {number}, \"{}\":\n", step.caption),
            });
            for reply in &step.replies {
                out.push_str(&match (reply.untranscribed, reply.text.as_str()) {
                    (true, _) => "I said something Bespoke couldn't transcribe.\n".to_owned(),
                    (false, "") => "I drew on the screen without a word.\n".to_owned(),
                    (false, text) => format!("\"{text}\"\n"),
                });
                for mark in &reply.marks {
                    out.push_str(&format!("[{}] I {}.\n", mark.number, mark.description));
                }
            }
            for path in self.pictures_showing_marks_of(&step.replies) {
                out.push_str(&format!("My marks in red: {}\n", path.display()));
            }
        }
        out
    }
}

struct Newest {
    session: u64,
    saved: Option<Arc<Saved>>,
}

static NEWEST: Mutex<Newest> = Mutex::new(Newest {
    session: 0,
    saved: None,
});

pub fn newest() -> Option<Arc<Saved>> {
    NEWEST
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .saved
        .clone()
}

fn publish(session: u64, saved: Option<Saved>) {
    let mut newest = NEWEST.lock().unwrap_or_else(PoisonError::into_inner);
    let a_later_session_began = session < newest.session;
    if a_later_session_began {
        return;
    }
    *newest = Newest {
        session,
        saved: saved.map(Arc::new),
    };
    drop(newest);
    HUB.changed();
}

pub fn folder() -> Option<PathBuf> {
    handoff::annotate_dir().map(|dir| dir.join("sessions"))
}

pub fn show_folder() {
    let Some(dir) = folder() else {
        return;
    };
    let opened = std::fs::create_dir_all(&dir)
        .map_err(anyhow::Error::from)
        .and_then(|()| handoff::open_path(&dir));
    if let Err(error) = opened {
        log::warn!("Couldn't open the sessions folder: {error:#}");
    }
}

/// The saved sessions' number and size on disk.
pub struct Usage {
    pub sessions: usize,
    pub size: String,
}

pub fn usage() -> Usage {
    let folder = folder();
    Usage {
        sessions: folder.as_deref().map_or(0, |dir| dirs_in(dir).count()),
        size: retention::format_bytes(folder.as_deref().map_or(0, retention::size_of)),
    }
}

fn dirs_in(folder: &Path) -> impl Iterator<Item = PathBuf> {
    std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == EXTENSION))
}

/// The saved sessions, newest first.
pub fn list() -> Vec<Saved> {
    folder().map_or_else(Vec::new, |dir| list_in(&dir))
}

fn list_in(folder: &Path) -> Vec<Saved> {
    let mut sessions: Vec<Saved> = dirs_in(folder)
        .filter_map(|dir| {
            Saved::load(&dir)
                .inspect_err(|error| log::warn!("Skipped a Collaborate session: {error:#}"))
                .ok()
        })
        .collect();
    sessions.sort_by_key(|saved| std::cmp::Reverse(saved.session.created_at_ms));
    sessions.truncate(handoff::LIBRARY_SIZE);
    sessions
}

/// Clears `newest` for a session that isn't saved, so nothing shows the one before it as live.
pub fn leave_unsaved(number: u64) {
    publish(number, None);
}

/// Starts writing a session down. The recorder stops when the hub drops the log.
pub fn record(number: u64, title: String, agent: String, display: TargetInfo) -> Option<Log> {
    publish(number, None);
    let folder = folder()?;
    let (sender, events) = flume::unbounded();
    let session = Session {
        version: VERSION,
        title,
        agent,
        created_at_ms: now_epoch_ms(),
        ..Session::default()
    };
    std::thread::Builder::new()
        .name("collaborate-record".into())
        .spawn(move || {
            let mut recorder = Recorder::new(&folder, session);
            for event in events {
                if let Err(error) = recorder.write(event) {
                    log::error!("Couldn't save the Collaborate session: {error:#}");
                } else if recorder.has_folder {
                    publish(number, Some(recorder.saved.clone()));
                }
            }
        })
        .inspect_err(|error| log::error!("Couldn't record the Collaborate session: {error}"))
        .ok()?;
    Some(Log {
        events: sender,
        display: Arc::new(display),
    })
}

struct Replaced(Shot);

struct Recorder {
    saved: Saved,
    has_folder: bool,
    pictures: usize,
}

impl Recorder {
    fn new(folder: &Path, session: Session) -> Self {
        Self {
            saved: Saved {
                dir: folder.join(format!("{}.{EXTENSION}", session.created_at_ms)),
                session,
            },
            has_folder: false,
            pictures: 0,
        }
    }

    fn write(&mut self, event: Event) -> Result<()> {
        let session = &mut self.saved.session;
        let mut picture = None;
        match event {
            Event::Caption { number, text } => session.step(number).caption = text,
            Event::Replied { number, reply } => session.step(number).replies.push(reply),
            Event::Ended { duration_ms } => {
                session.duration_ms = Some(duration_ms);
                let nothing_happened = session.steps.is_empty();
                if nothing_happened {
                    return Ok(());
                }
            }
            Event::Pictured {
                number,
                picture: new,
            } => picture = Some((number, new)),
            Event::Flush(done) => {
                let _ = done.send(());
                return Ok(());
            }
        }
        let pictures = self.saved.dir.join(PICTURES);
        if !self.has_folder {
            std::fs::create_dir_all(&pictures)
                .with_context(|| format!("Could not create {}", pictures.display()))?;
            self.has_folder = true;
        }
        let cover = self.cover();
        let replaced = match picture {
            Some((number, picture)) => self.add_picture(number, &picture)?,
            None => None,
        };
        self.save_then_delete(replaced)?;
        if let Some(new) = self.cover().filter(|new| cover.as_ref() != Some(new))
            && let Err(error) = thumbnail::write(&pictures.join(new), &self.saved.dir)
        {
            log::warn!("Couldn't write a session's thumbnail: {error:#}");
        }
        Ok(())
    }

    fn save_then_delete(&self, replaced: Option<Replaced>) -> Result<()> {
        let json = serde_json::to_vec_pretty(&self.saved.session)?;
        replace(&self.saved.dir.join(MANIFEST), &json)?;
        if let Some(Replaced(old)) = replaced {
            let _ = std::fs::remove_file(self.saved.dir.join(PICTURES).join(old.file));
        }
        Ok(())
    }

    fn cover(&self) -> Option<String> {
        self.saved.session.cover().map(|shot| shot.file.clone())
    }

    fn add_picture(&mut self, number: usize, picture: &Picture) -> Result<Option<Replaced>> {
        let shots = &mut self.saved.session.step(number).shots;
        if picture.pins.is_empty() && !shots.is_empty() {
            return Ok(None);
        }
        self.pictures += 1;
        let shot = Shot {
            // A new name for each picture, because GPUI caches images by path.
            file: format!("{number:02}-{}.png", self.pictures),
            width: picture.frame.width,
            height: picture.frame.height,
            ring: picture.undrawn_ring,
            ring_color: picture.ring_color,
            pins: picture.pins.clone(),
        };
        let path = self.saved.dir.join(PICTURES).join(&shot.file);
        std::fs::write(&path, encode_png(&picture.frame)?)
            .with_context(|| format!("Could not write {}", path.display()))?;
        let shows = |pin: &Pin| shot.pins.iter().any(|new| new.mark == pin.mark);
        let replaced = shots.pop_if(|last| last.pins.iter().all(shows));
        shots.push(shot);
        Ok(replaced.map(Replaced))
    }
}

fn replace(path: &Path, bytes: &[u8]) -> Result<()> {
    let partial = path.with_extension("partial");
    std::fs::write(&partial, bytes)
        .with_context(|| format!("Could not write {}", partial.display()))?;
    std::fs::rename(&partial, path)
        .with_context(|| format!("Could not move {} into place", partial.display()))
}

#[cfg(test)]
mod tests;
