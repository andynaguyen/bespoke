//! Collaborate's sidebar page: the running session, the saved ones, how to set it up, and the
//! apps agents may use.

mod session;
mod setup;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::select;
use gpui::{
    AnyElement, App, Context, Entity, FontWeight, Resource, RetainAllImageCache, ScrollHandle,
    SharedString, Task, Window, div, prelude::*, px,
};

use crate::annotate::audio::MIC_LEVEL_EVENT;
use crate::annotate::collaborate::sessions::{self, Saved, Shot};
use crate::annotate::collaborate::{self, Live, Logo};
use crate::annotate::{cua, retention, thumbnail};
use crate::app_handle::{AppEvent, AppHandle};
use crate::i18n::{t, t_count, t_with};
use crate::settings::McpReach;
use crate::ui::capsule::{self, Colors};
use crate::ui::components::{
    Button, ButtonVariant, RowDirection, SegmentedControl, SettingContainer, SettingsGroup,
    ToggleSwitchRow, icon,
};
use crate::ui::dates;
use crate::ui::event_bus::event_bus;
use crate::ui::shell::Toolbar;
use crate::ui::stores::SettingsStore;
use crate::ui::theme::{CONTROL_HEIGHT, palette};
use crate::ui::toast;

use super::access_board::AccessBoard;
use super::agent_access::{self, AgentAccess};
use super::library::{self, Card};
use super::{PageLayout, rows};

const CONTROL: &str = "annotate_control_apps";
const TICK: Duration = Duration::from_secs(1);
const COPIED: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Sessions,
    Apps,
}

impl Tab {
    fn id(self) -> &'static str {
        match self {
            Tab::Sessions => "sessions",
            Tab::Apps => "apps",
        }
    }
}

enum View {
    Library,
    Live,
    Session(Item),
}

/// A saved session with the paths of the pictures it still has.
#[derive(Clone)]
struct Item {
    saved: Arc<Saved>,
    thumbnail: Option<PathBuf>,
    /// A list for each step.
    pictures: Vec<Vec<(Shot, PathBuf)>>,
}

impl Item {
    fn read(saved: Arc<Saved>) -> Self {
        let picture = |shot: &Shot| Some((shot.clone(), saved.picture(shot)?));
        Self {
            thumbnail: thumbnail::existing(&saved.dir),
            pictures: saved
                .session
                .steps
                .iter()
                .map(|step| step.shots.iter().filter_map(picture).collect())
                .collect(),
            saved,
        }
    }

    fn paths(&self) -> impl DoubleEndedIterator<Item = &PathBuf> {
        self.pictures.iter().flatten().map(|(_, path)| path)
    }
}

pub struct CollaboratePage {
    tab: Tab,
    view: View,
    /// Saved sessions, newest first. `None` until the first read.
    items: Option<Vec<Item>>,
    live: Option<Live>,
    /// The session being written, or the one written last.
    newest: Option<Item>,
    access: Entity<AgentAccess>,
    control: cua::Status,
    apps: Option<Entity<AccessBoard>>,
    /// Agent Access was off when the page opened, so the steps stay up once it's on.
    setting_up: bool,
    copied: bool,
    levels: [f32; capsule::METER_BARS],
    scroll: ScrollHandle,
    /// The open session's pictures. Replacing or dropping this frees them.
    pictures: Entity<RetainAllImageCache>,
    /// Pictures that a newer one took the place of, to free at the next render.
    replaced: Vec<PathBuf>,
    _load: Task<()>,
    _watch: Task<()>,
}

impl CollaboratePage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        cx.observe(&SettingsStore::global(cx), |_, _, cx| cx.notify())
            .detach();
        let access = cx.new(AgentAccess::new);
        cx.observe(&access, |_, _, cx| cx.notify()).detach();
        cx.subscribe(&event_bus(cx), |this, _, event: &AppEvent, cx| {
            if this.watching()
                && event.name == MIC_LEVEL_EVENT
                && let Some(levels) = event.parse::<Vec<f32>>()
            {
                capsule::smooth_levels(&mut this.levels, &levels);
                cx.notify();
            }
        })
        .detach();
        let watch = cx.spawn(async move |this, cx| {
            let mut changes = collaborate::changes();
            loop {
                {
                    let changed = std::pin::pin!(changes.changed());
                    select(changed, cx.background_executor().timer(TICK)).await;
                }
                if this.update(cx, |this, cx| this.follow(cx)).is_err() {
                    break;
                }
            }
        });
        let live = collaborate::live();
        let mut this = Self {
            tab: Tab::Sessions,
            view: if live.is_some() {
                View::Live
            } else {
                View::Library
            },
            items: None,
            live,
            newest: sessions::newest().map(Item::read),
            access,
            control: cua::status(),
            apps: None,
            setting_up: agent_access::reach(cx) == McpReach::Off,
            copied: false,
            levels: [0.; capsule::METER_BARS],
            scroll: ScrollHandle::new(),
            pictures: RetainAllImageCache::new(cx),
            replaced: Vec::new(),
            _load: Task::ready(()),
            _watch: watch,
        };
        this.reload(cx);
        this
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        self._load = cx.spawn(async move |this, cx| {
            let items = crate::runtime::spawn_blocking(|| {
                let sessions = sessions::list().into_iter().map(Arc::new);
                sessions.map(Item::read).collect::<Vec<_>>()
            })
            .await
            .unwrap_or_default();
            let _ = this.update(cx, |this, cx| {
                this.items = Some(items);
                cx.notify();
            });
        });
    }

    fn watching(&self) -> bool {
        self.tab == Tab::Sessions && matches!(self.view, View::Live)
    }

    fn follow(&mut self, cx: &mut Context<Self>) {
        let control = cua::status();
        if self.control != control {
            self.control = control;
            cx.notify();
        }
        let live = collaborate::live();
        let newest = sessions::newest();
        let written = match (&newest, &self.newest) {
            (Some(new), Some(old)) => !Arc::ptr_eq(new, &old.saved),
            (new, old) => new.is_some() != old.is_some(),
        };
        // The clock on screen moves every second, even when nothing else does.
        if live.is_none() && self.live.is_none() && !written {
            return;
        }
        if written {
            let newest = newest.map(Item::read);
            let gone = self.newest.iter().flat_map(Item::paths).filter(|&old| {
                let mut kept = newest.iter().flat_map(Item::paths);
                kept.all(|path| path != old)
            });
            self.replaced.extend(gone.cloned());
            self.newest = newest;
            if let (View::Session(open), Some(newest)) = (&mut self.view, &self.newest)
                && open.saved.dir == newest.saved.dir
            {
                *open = newest.clone();
            }
        }
        let was_live = std::mem::replace(&mut self.live, live).is_some();
        let is_live = self.live.is_some();
        if is_live && !was_live && matches!(self.view, View::Library) {
            self.show(View::Live, cx);
        }
        if !is_live && matches!(self.view, View::Live) {
            let ended = self.newest.clone();
            self.show(ended.map_or(View::Library, View::Session), cx);
        }
        if !is_live && (was_live || written) {
            self.reload(cx);
        }
        cx.notify();
    }

    fn show(&mut self, view: View, cx: &mut Context<Self>) {
        self.view = view;
        self.copied = false;
        self.scroll = ScrollHandle::new();
        self.pictures = RetainAllImageCache::new(cx);
        cx.notify();
    }

    fn copy(&mut self, item: &Item, cx: &mut Context<Self>) {
        let text = item.saved.for_agent();
        if let Err(error) = AppHandle::global().clipboard().write_text(text) {
            log::error!("Copying a Collaborate session failed: {error}");
            toast::error(t("mcp.copyFailed"), cx);
            return;
        }
        self.copied = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COPIED).await;
            let _ = this.update(cx, |this, cx| {
                this.copied = false;
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn delete(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        if let Some(items) = &mut self.items {
            items.retain(|item| item.saved.dir != dir);
        }
        self._load = Task::ready(());
        self.show(View::Library, cx);
        cx.spawn(async move |this, cx| {
            let trashed = crate::runtime::spawn_blocking(move || retention::trash(&dir)).await;
            let _ = this.update(cx, |this, cx| {
                if let Err(error) = trashed.map_err(anyhow::Error::from).flatten() {
                    log::error!("Couldn't delete a Collaborate session: {error:#}");
                    toast::error(t("collaborate.deleteFailed"), cx);
                }
                this.reload(cx);
            });
        })
        .detach();
    }

    fn back_button(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        Button::new("session-back")
            .variant(ButtonVariant::Secondary)
            .w(px(32.))
            .px(px(0.))
            .title(t("collaborate.back"))
            .on_click(cx.listener(|this, _, _, cx| this.show(View::Library, cx)))
            .child(icon("chevron-left").size(px(16.)))
    }

    fn session_toolbar(&self, item: &Item, cx: &mut Context<Self>) -> Toolbar {
        let session = &item.saved.session;
        let mut meta = session.agent.clone();
        if let Some(duration) = duration(session.duration_ms) {
            meta = format!("{meta} · {duration}");
        }
        let dir = item.saved.dir.clone();
        let copied = item.clone();
        Toolbar::new()
            .leading(self.back_button(cx))
            .title(session.title.clone())
            .logo(Logo::of(&session.agent).draw(&Colors::current(cx)))
            .meta(meta)
            .action(
                Button::new("session-delete")
                    .variant(ButtonVariant::Secondary)
                    .title(t("collaborate.delete"))
                    .w(CONTROL_HEIGHT)
                    .px(px(0.))
                    .on_click(cx.listener(move |this, _, _, cx| this.delete(dir.clone(), cx)))
                    .child(icon("trash-2").size(px(14.))),
            )
            .action(
                Button::new("session-copy")
                    .gap(px(6.))
                    .on_click(cx.listener(move |this, _, _, cx| this.copy(&copied, cx)))
                    .child(icon(if self.copied { "check" } else { "copy" }).size(px(14.)))
                    .child(if self.copied {
                        t("mcp.copied")
                    } else {
                        t("collaborate.copyForAgent")
                    }),
            )
    }

    fn live_toolbar(&self, live: &Live, cx: &mut Context<Self>) -> Toolbar {
        let c = Colors::current(cx);
        let elapsed = live.begun.map_or(0, |begun| begun.elapsed().as_secs());
        let muted = live.muted;
        Toolbar::new()
            .leading(
                div()
                    .flex()
                    .row_dir()
                    .items_center()
                    .gap_3()
                    .child(self.back_button(cx))
                    .child(capsule::live_dot(true, &c)),
            )
            .title(live.title.clone())
            .logo(Logo::of(&live.agent).draw(&c))
            .meta(format!(
                "{} · {}:{:02}",
                live.agent,
                elapsed / 60,
                elapsed % 60
            ))
            .action(
                Button::new("session-mute")
                    .variant(ButtonVariant::Secondary)
                    .gap(px(6.))
                    .on_click(move |_, _, _| collaborate::mute(!muted))
                    .child(icon(if muted { "mic" } else { "pause" }).size(px(14.)))
                    .child(t(if muted {
                        "annotate.collaborate.unmute"
                    } else {
                        "annotate.collaborate.mute"
                    })),
            )
            .action(
                Button::new("session-end")
                    .variant(ButtonVariant::Secondary)
                    .text_color(palette(cx).error)
                    .on_click(|_, _, _| collaborate::end_session())
                    .child(t("annotate.collaborate.end")),
            )
    }

    fn tabs(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let page = cx.entity().downgrade();
        SegmentedControl::new(
            "collaborate-tab",
            [Tab::Sessions, Tab::Apps]
                .map(|tab| {
                    (
                        tab.id().into(),
                        t(&format!("collaborate.tabs.{}", tab.id())),
                    )
                })
                .into(),
            self.tab.id(),
            move |id, _, cx| {
                let tab = if id.as_ref() == Tab::Apps.id() {
                    Tab::Apps
                } else {
                    Tab::Sessions
                };
                let _ = page.update(cx, |this, cx| {
                    this.tab = tab;
                    cx.notify();
                });
            },
        )
    }

    /// Whether to show the steps that connect an agent, in place of an empty library.
    fn needs_setup(&self, cx: &App) -> bool {
        self.is_empty() && (self.setting_up || agent_access::reach(cx) == McpReach::Off)
    }

    fn is_empty(&self) -> bool {
        self.live.is_none() && self.items.as_ref().is_some_and(Vec::is_empty)
    }

    fn library(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(items) = &self.items else {
            return div().into_any_element();
        };
        let mut cards = Vec::new();
        if let Some(live) = &self.live {
            cards.push(self.live_card(live, cx));
        }
        let writing = self.live.as_ref().and(self.newest.as_ref());
        let saved = items
            .iter()
            .filter(|item| writing.is_none_or(|writing| writing.saved.dir != item.saved.dir));
        for (index, item) in saved.enumerate() {
            cards.push(self.session_card(index, item, cx));
        }
        library::grid(cards).into_any_element()
    }

    fn live_card(&self, live: &Live, cx: &mut Context<Self>) -> AnyElement {
        let card = Card {
            // `thumbnail.png` changes while the session runs, and GPUI keeps the first image it
            // reads from a path.
            picture: self
                .newest
                .as_ref()
                .and_then(|item| item.paths().next_back().cloned()),
            pictures: Some(self.pictures.clone()),
            pill: Some(t("collaborate.live")),
            live: true,
            logo: Some(Logo::of(&live.agent).draw(&Colors::current(cx))),
            title: live.title.clone().into(),
            details: vec![live.status.clone()],
        };
        library::card("session-live", card, cx)
            .on_click(cx.listener(|this, _, _, cx| this.show(View::Live, cx)))
            .into_any_element()
    }

    fn session_card(&self, index: usize, item: &Item, cx: &mut Context<Self>) -> AnyElement {
        let session = &item.saved.session;
        let mut details = vec![dates::moment_label(session.created_at_ms).into()];
        let marks = session.marks();
        if marks > 0 {
            details.push(t_count("annotate.capsule.marks", marks as i64, &[]));
        }
        let card = Card {
            picture: item.thumbnail.clone(),
            pictures: None,
            pill: duration(session.duration_ms),
            live: false,
            logo: Some(Logo::of(&session.agent).draw(&Colors::current(cx))),
            title: session.title.clone().into(),
            details,
        };
        let open = item.clone();
        library::card(("session-card", index), card, cx)
            .on_click(cx.listener(move |this, _, _, cx| this.show(View::Session(open.clone()), cx)))
            .into_any_element()
    }

    fn control_apps(&self, reach: McpReach, cx: &App) -> AnyElement {
        let enabled = SettingsStore::get(cx).annotate_control_apps;
        let description = match (&self.control, enabled) {
            (cua::Status::Downloading(percent), true) => {
                t_with("collaborate.control.downloading", &[("percent", percent)])
            }
            (cua::Status::Failed(error), true) => {
                t_with("collaborate.control.failed", &[("error", error)])
            }
            (cua::Status::Ready, true) if reach == McpReach::Local => {
                t("collaborate.control.onLocal")
            }
            (cua::Status::Ready, true) => t("collaborate.control.on"),
            _ => t("collaborate.control.off"),
        };
        ToggleSwitchRow::new(
            CONTROL,
            t("collaborate.control.title"),
            description,
            enabled,
        )
        .on_change(|enabled, _, cx| {
            rows::set(
                cx,
                CONTROL,
                move |s| s.annotate_control_apps = enabled,
                move |app| cua::set_enabled(app, enabled),
            );
        })
        .into_any_element()
    }

    fn allowed_apps(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let reach = agent_access::reach(cx);
        let row = if reach == McpReach::Off {
            SettingContainer::new(t("mcp.access.title"))
                .description(setup::access_description(self.access.read(cx), cx))
                .child(agent_access::reach_control("collaborate-apps-reach", cx))
                .into_any_element()
        } else {
            self.control_apps(reach, cx)
        };
        if reach == McpReach::Off || !SettingsStore::get(cx).annotate_control_apps {
            self.apps = None;
        } else if self.apps.is_none() {
            self.apps = Some(cx.new(|cx| AccessBoard::new(window, cx)));
        }
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_5()
            .child(SettingsGroup::new().child(row))
            .children(self.apps.clone())
            .into_any_element()
    }

    /// Shows a state of the page for a dev snapshot, with the sessions of the folder in `HOME`.
    #[cfg(debug_assertions)]
    pub fn dev_show(&mut self, state: &str, cx: &mut Context<Self>) {
        self.tab = if state == "apps" {
            Tab::Apps
        } else {
            Tab::Sessions
        };
        self._load = Task::ready(());
        let items: Vec<Item> = sessions::list()
            .into_iter()
            .map(|saved| Item::read(Arc::new(saved)))
            .collect();
        let first = items.first().cloned();
        self.items = Some(items);
        self.live = None;
        self.show(View::Library, cx);
        match (state, first) {
            ("open", Some(first)) => self.show(View::Session(first), cx),
            ("live" | "live-card", Some(first)) => {
                let session = &first.saved.session;
                self.live = Some(Live {
                    title: session.title.clone(),
                    agent: session.agent.clone(),
                    caption: session
                        .steps
                        .last()
                        .map(|step| (step.number, step.caption.clone())),
                    status: t("annotate.collaborate.listening"),
                    begun: std::time::Instant::now().checked_sub(Duration::from_secs(72)),
                    hears: true,
                    muted: false,
                });
                self.levels = [0.4, 0.8, 0.6, 0.3, 0.1];
                self.newest = Some(first);
                self._watch = Task::ready(());
                if state == "live" {
                    self.show(View::Live, cx);
                }
            }
            ("empty" | "setup", _) => {
                self.items = Some(Vec::new());
                self.setting_up = state == "setup";
            }
            _ => {}
        }
        cx.notify();
    }
}

/// `None` for a session that never ended, because Bespoke quit during it.
fn duration(ms: u64) -> Option<SharedString> {
    let seconds = ms.div_ceil(1_000) as i64;
    match seconds {
        0 => None,
        1..60 => Some(t_count("collaborate.seconds", seconds, &[])),
        _ => Some(t_count("collaborate.minutes", (seconds + 30) / 60, &[])),
    }
}

impl super::Page for CollaboratePage {
    fn toolbar(&mut self, cx: &mut Context<Self>) -> Toolbar {
        if self.tab == Tab::Sessions {
            match (&self.view, &self.live) {
                (View::Session(item), _) => return self.session_toolbar(item, cx),
                (View::Live, Some(live)) => return self.live_toolbar(live, cx),
                _ => {}
            }
            if self.needs_setup(cx) && agent_access::reach(cx) == McpReach::Off {
                return Toolbar::new();
            }
        }
        let toolbar = Toolbar::new().tabs(self.tabs(cx));
        if self.tab == Tab::Apps || self.is_empty() {
            return toolbar;
        }
        toolbar.action(
            Button::new("sessions-folder")
                .variant(ButtonVariant::Secondary)
                .title(t("collaborate.folder"))
                .w(CONTROL_HEIGHT)
                .px(px(0.))
                .child(icon("folder-open").size(px(13.)))
                .on_click(|_, _, _| sessions::show_folder()),
        )
    }

    fn layout(&self, _cx: &App) -> PageLayout {
        match (self.tab, &self.view) {
            (Tab::Sessions, View::Live | View::Session(_)) => PageLayout::Fill,
            _ => PageLayout::Padded,
        }
    }
}

impl Render for CollaboratePage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        for path in std::mem::take(&mut self.replaced) {
            self.pictures.update(cx, |pictures, cx| {
                pictures.remove(&Resource::from(path), window, cx);
            });
        }
        if self.tab == Tab::Apps {
            return self.allowed_apps(window, cx);
        }
        match (&self.view, &self.live) {
            (View::Session(item), _) => {
                session::steps(item, &self.scroll, &self.pictures, cx).into_any_element()
            }
            (View::Live, Some(live)) => session::live(
                live,
                self.newest.as_ref(),
                &self.levels,
                &self.scroll,
                &self.pictures,
                window.viewport_size().height,
                cx,
            )
            .into_any_element(),
            _ if self.needs_setup(cx) => setup::steps(self.access.read(cx), cx).into_any_element(),
            _ if self.is_empty() => setup::empty(cx).into_any_element(),
            _ => self.library(cx),
        }
    }
}

fn heading(text: SharedString) -> impl IntoElement {
    use crate::ui::components::Typography;
    div()
        .text_px(15.)
        .font_weight(FontWeight::SEMIBOLD)
        .child(text)
}
