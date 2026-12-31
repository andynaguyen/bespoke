//! Saves each Collaborate session to `annotate/sessions/<time>.session`: `session.json`, a picture
//! of the window each caption was about, and a thumbnail for the session's card.

mod picture;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

pub use self::picture::{Picture, PictureTaker, picture, screen};
use super::HUB;
use super::compose::SeenMark;
use crate::annotate::bundle::now_epoch_ms;
use crate::annotate::model::TargetInfo;
use crate::annotate::render::encode_png;
use crate::annotate::{handoff, thumbnail};

pub const EXTENSION: &str = "session";
pub const MANIFEST: &str = "session.json";
/// What holds a session's pixels. The rest of its folder is text.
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
    pub duration_ms: u64,
    pub steps: Vec<Step>,
}

/// One caption and what the user answered while it was up. Step 0 holds what they said before the
/// first caption.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Step {
    pub number: usize,
    pub caption: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shot: Option<Shot>,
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
    pub fn new(text: &str, marks: &[SeenMark], untranscribed: bool) -> Self {
        Self {
            text: with_session_numbers(text, marks),
            untranscribed,
            marks: marks
                .iter()
                .map(|mark| Mark {
                    number: mark.number,
                    description: mark.description.clone(),
                })
                .collect(),
        }
    }
}

/// `compose` numbers the marks of each sentence from 1. A session numbers them across all of its
/// sentences, so a number names one mark on the page.
fn with_session_numbers(text: &str, marks: &[SeenMark]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('[') {
        let (before, reference) = rest.split_at(start);
        out.push_str(before);
        let mark = reference.find(']').and_then(|end| {
            let index = reference[1..end].parse::<usize>().ok()?.checked_sub(1)?;
            Some((marks.get(index)?, end + 1))
        });
        let taken = match mark {
            Some((mark, length)) => {
                out.push_str(&format!("[{}]", mark.number));
                length
            }
            None => {
                out.push('[');
                1
            }
        };
        rest = &reference[taken..];
    }
    out.push_str(rest);
    out
}

impl Session {
    pub fn marks(&self) -> usize {
        self.replies().map(|reply| reply.marks.len()).sum()
    }

    fn replies(&self) -> impl Iterator<Item = &Reply> {
        self.steps.iter().flat_map(|step| &step.replies)
    }

    /// The last picture they drew on, or the last picture when they drew nothing.
    fn cover(&self) -> Option<&Shot> {
        let shots = || self.steps.iter().filter_map(|step| step.shot.as_ref());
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
}

/// Where the hub sends what happens in a session, and the display it happens on.
#[derive(Clone)]
pub struct Log {
    pub events: flume::Sender<Event>,
    pub display: Arc<TargetInfo>,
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

    /// The session as text for an agent, with the paths of the pictures they drew on.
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
            if let Some(shot) = step.shot.as_ref().filter(|shot| !shot.pins.is_empty())
                && let Some(path) = self.picture(shot)
            {
                out.push_str(&format!("My marks in red: {}\n", path.display()));
            }
        }
        out
    }
}

/// The session a recorder is writing or wrote last. A sentence can still join it for a few seconds
/// after it ends.
static NEWEST: Mutex<Option<Arc<Saved>>> = Mutex::new(None);

pub fn newest() -> Option<Arc<Saved>> {
    NEWEST
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

fn publish(saved: Option<Saved>) {
    *NEWEST.lock().unwrap_or_else(PoisonError::into_inner) = saved.map(Arc::new);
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

/// The saved sessions, newest first.
pub fn list() -> Vec<Saved> {
    folder().map_or_else(Vec::new, |dir| list_in(&dir))
}

fn list_in(folder: &Path) -> Vec<Saved> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut sessions: Vec<Saved> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == EXTENSION))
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

/// Starts writing a session down. The recorder stops when the hub drops the log.
pub fn record(title: String, agent: String, display: TargetInfo) -> Option<Log> {
    let folder = folder()?;
    let (sender, events) = flume::unbounded();
    let session = Session {
        version: VERSION,
        title,
        agent,
        created_at_ms: now_epoch_ms(),
        ..Session::default()
    };
    publish(None);
    std::thread::Builder::new()
        .name("collaborate-record".into())
        .spawn(move || {
            let mut recorder = Recorder::new(&folder, session);
            for event in events {
                match recorder.write(event) {
                    Ok(true) => publish(Some(recorder.saved.clone())),
                    Ok(false) => {}
                    Err(error) => log::error!("Couldn't save the Collaborate session: {error:#}"),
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

struct Recorder {
    saved: Saved,
    begun: bool,
    pictures: usize,
}

impl Recorder {
    fn new(folder: &Path, session: Session) -> Self {
        Self {
            saved: Saved {
                dir: folder.join(format!("{}.{EXTENSION}", session.created_at_ms)),
                session,
            },
            begun: false,
            pictures: 0,
        }
    }

    /// `false` while nothing has happened that's worth a folder.
    fn write(&mut self, event: Event) -> Result<bool> {
        if !self.begun {
            if matches!(event, Event::Ended { .. }) {
                return Ok(false);
            }
            std::fs::create_dir_all(self.saved.dir.join(PICTURES))
                .with_context(|| format!("Could not create {}", self.saved.dir.display()))?;
            self.begun = true;
        }
        let session = &mut self.saved.session;
        match event {
            Event::Caption { number, text } => session.step(number).caption = text,
            Event::Replied { number, reply } => session.step(number).replies.push(reply),
            Event::Ended { duration_ms } => session.duration_ms = duration_ms,
            Event::Pictured { number, picture } => self.keep(number, &picture)?,
        }
        let json = serde_json::to_vec_pretty(&self.saved.session)?;
        replace(&self.saved.dir.join(MANIFEST), &json)?;
        Ok(true)
    }

    fn keep(&mut self, number: usize, picture: &Picture) -> Result<()> {
        let drawn_on = |shot: &Shot| !shot.pins.is_empty();
        let step = self.saved.session.step(number);
        if picture.pins.is_empty() && step.shot.as_ref().is_some_and(drawn_on) {
            return Ok(());
        }
        self.pictures += 1;
        let shot = Shot {
            // A new name for each picture, because GPUI caches images by path.
            file: format!("{number:02}-{}.png", self.pictures),
            width: picture.frame.width,
            height: picture.frame.height,
            ring: picture.ring,
            pins: picture.pins.clone(),
        };
        let folder = self.saved.dir.join(PICTURES);
        let path = folder.join(&shot.file);
        std::fs::write(&path, encode_png(&picture.frame)?)
            .with_context(|| format!("Could not write {}", path.display()))?;
        let file = shot.file.clone();
        if let Some(old) = step.shot.replace(shot) {
            let _ = std::fs::remove_file(folder.join(old.file));
        }
        let cover = self.saved.session.cover();
        if cover.is_some_and(|cover| cover.file == file) {
            thumbnail::write(&path, &self.saved.dir)?;
        }
        Ok(())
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
