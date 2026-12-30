use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::annotate::handoff::{KeyframeRow, LIBRARY_SIZE};
use crate::annotate::thumbnail;
use chrono::{Local, TimeZone};
use gpui::{
    AnyElement, App, Context, Entity, FontWeight, Global, ObjectFit, RetainAllImageCache,
    ScrollHandle, SharedString, Task, div, img, prelude::*, px, rems,
};
use gpui_component::scroll::ScrollableElement;

use crate::i18n::{t, t_count, t_with};
use crate::ui::components::{
    Button, ButtonVariant, KeyboardFocus, RowDirection, SegmentedControl, Typography, icon,
};
use crate::ui::dates;
use crate::ui::shell::Toolbar;
use crate::ui::stores::{Export, ExportStore, SettingsStore};
use crate::ui::theme::{Alpha, CONTROL_HEIGHT, palette, radius};

use super::PageLayout;

const INSPECTOR_WIDTH: f32 = 360.;
const COLUMNS: usize = 3;

fn empty_hint(cx: &App) -> impl IntoElement {
    let hold = SettingsStore::get(cx).annotate_shortcut_activation
        == crate::settings::ShortcutActivation::PushToTalk;
    let hint = t(if hold {
        "annotate.library.emptyHintHold"
    } else {
        "annotate.library.emptyHint"
    });
    super::annotate::record_shortcut_hint(hint, "{{record}}", 20., cx).text_px(13.)
}

#[derive(Default)]
struct PendingInspect(Option<PathBuf>);

impl Global for PendingInspect {}

pub fn inspect(dir: PathBuf, cx: &mut App) {
    cx.default_global::<PendingInspect>().0 = Some(dir);
    crate::ui::show_section(crate::ui::shell::Section::Annotate, cx);
    cx.refresh_windows();
}

#[derive(Clone)]
struct Item {
    dir: PathBuf,
    title: SharedString,
    created_at_ms: u64,
    duration: SharedString,
    marks: usize,
    thumbnail: Option<PathBuf>,
    sheet: Option<PathBuf>,
    rows: Vec<KeyframeRow>,
    sheet_aspect: f32,
    row_aspects: Vec<f32>,
    exportable: bool,
}

impl Item {
    fn read(capture: &crate::annotate::handoff::Capture) -> Self {
        let sheet = capture.contact_sheet(false).ok();
        let rows = capture.keyframe_rows();
        Self {
            dir: capture.dir().to_path_buf(),
            title: capture.target().into(),
            created_at_ms: capture.created_at_ms(),
            duration: capture.duration().into(),
            marks: capture.marks(),
            thumbnail: thumbnail::existing(capture.dir()),
            sheet_aspect: sheet.as_deref().map_or(1.6, png_aspect),
            row_aspects: rows.iter().map(|row| png_aspect(&row.path)).collect(),
            sheet,
            rows,
            exportable: crate::annotate::export::available(capture),
        }
    }

    fn when(&self) -> String {
        let Some(time) = Local
            .timestamp_millis_opt(self.created_at_ms as i64)
            .single()
        else {
            return String::new();
        };
        format!(
            "{} {}",
            dates::day_label(time.date_naive()),
            dates::time_label(time)
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Sheet,
    Keyframe,
}

/// The Captures library, Annotate's sidebar page.
pub struct Captures {
    items: Option<Vec<Item>>,
    open: Option<Item>,
    stage: Stage,
    keyframe: usize,
    copied: bool,
    retried: Option<PathBuf>,
    stage_scroll: ScrollHandle,
    timeline_scroll: ScrollHandle,
    /// The open capture's full-size images. Replacing or dropping this frees them, while
    /// thumbnails stay in GPUI's global cache so returning to the page doesn't redraw them.
    full_images: Entity<RetainAllImageCache>,
    _load: Task<()>,
}

impl Captures {
    pub fn new(cx: &mut Context<Self>) -> Self {
        cx.observe(&ExportStore::global(cx), |_, _, cx| cx.notify())
            .detach();
        let mut this = Self {
            items: None,
            open: None,
            stage: Stage::Sheet,
            keyframe: 0,
            copied: false,
            retried: None,
            stage_scroll: ScrollHandle::new(),
            timeline_scroll: ScrollHandle::new(),
            full_images: RetainAllImageCache::new(cx),
            _load: Task::ready(()),
        };
        this.reload(cx);
        this
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self._load = cx.spawn(async move |this, cx| {
            let (captures, items) = crate::runtime::spawn_blocking(|| {
                let captures = crate::annotate::handoff::recent_captures(LIBRARY_SIZE);
                let items: Vec<Item> = captures.iter().map(Item::read).collect();
                (captures, items)
            })
            .await
            .unwrap_or_default();
            let missing = items.iter().any(|item| item.thumbnail.is_none());
            let _ = this.update(cx, |this, cx| {
                this.items = Some(items);
                this.take_pending(cx);
                cx.notify();
            });
            if !missing {
                return;
            }
            let thumbnails = crate::runtime::spawn_blocking(move || {
                thumbnail::fill_missing(&captures);
                captures
                    .iter()
                    .map(|capture| thumbnail::existing(capture.dir()))
                    .collect::<Vec<_>>()
            })
            .await
            .unwrap_or_default();
            let _ = this.update(cx, |this, cx| {
                if let Some(items) = &mut this.items {
                    for (item, thumbnail) in items.iter_mut().zip(thumbnails) {
                        item.thumbnail = thumbnail;
                    }
                }
                cx.notify();
            });
        });
    }

    pub fn take_pending(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = cx.default_global::<PendingInspect>().0.clone() else {
            return;
        };
        let Some(items) = &self.items else {
            return;
        };
        if let Some(item) = items.iter().find(|item| item.dir == dir).cloned() {
            cx.global_mut::<PendingInspect>().0 = None;
            self.retried = None;
            self.open_item(item, cx);
        } else if self.retried.as_deref() == Some(dir.as_path()) {
            cx.global_mut::<PendingInspect>().0 = None;
            self.retried = None;
        } else {
            self.retried = Some(dir);
            self.reload(cx);
        }
    }

    fn open_item(&mut self, item: Item, cx: &mut Context<Self>) {
        self.open = Some(item);
        self.stage = Stage::Sheet;
        self.keyframe = 0;
        self.copied = false;
        self.stage_scroll = ScrollHandle::new();
        self.timeline_scroll = ScrollHandle::new();
        self.full_images = RetainAllImageCache::new(cx);
        cx.notify();
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.open = None;
        self.full_images = RetainAllImageCache::new(cx);
        cx.notify();
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        let Some(item) = &self.open else {
            return;
        };
        match crate::annotate::handoff::copy_bundle_to_clipboard(&item.dir) {
            Ok(()) => {
                self.copied = true;
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(Duration::from_secs(2)).await;
                    let _ = this.update(cx, |this, cx| {
                        this.copied = false;
                        cx.notify();
                    });
                })
                .detach();
            }
            Err(e) => {
                log::warn!("Copying the capture failed: {e}");
                crate::ui::toast::error(t("annotate.library.copyFailed"), cx);
            }
        }
        cx.notify();
    }

    fn export_button(&self, item: &Item, cx: &mut Context<Self>) -> AnyElement {
        let state = ExportStore::global(cx).read(cx).get(&item.dir);
        let (dir, created_at_ms) = (item.dir.clone(), item.created_at_ms);
        let label = match state {
            Some(Export::Percent(percent)) => t_with(
                "annotate.library.exporting",
                &[("percent", &percent.to_string())],
            ),
            Some(Export::Done) => t("annotate.library.exported"),
            Some(Export::Choosing) | None => t("annotate.library.exportVideo"),
        };
        let busy = matches!(state, Some(Export::Choosing | Export::Percent(_)));
        let glyph = if state == Some(Export::Done) {
            "check"
        } else {
            "download"
        };
        Button::new("capture-export")
            .variant(ButtonVariant::Secondary)
            .gap(px(6.))
            .disabled(busy || !item.exportable)
            .when(!item.exportable, |button| {
                button.title(t("annotate.library.exportUnavailable"))
            })
            .on_click(move |_, _, cx| {
                ExportStore::global(cx)
                    .update(cx, |store, cx| store.start(dir.clone(), created_at_ms, cx));
            })
            .child(icon(glyph).size(px(14.)))
            .child(label)
            .into_any_element()
    }

    fn capture_toolbar(&self, cx: &mut Context<Self>) -> Option<Toolbar> {
        let item = self.open.as_ref()?;
        let back = cx.entity().downgrade();
        let tabs = cx.entity().downgrade();
        let rows = item.rows.len();
        let meta = format!(
            "{} · {} · {}",
            item.title,
            item.duration,
            t_count("annotate.library.keyframes", rows as i64, &[])
        );
        Some(
            Toolbar::new()
                .tabs(
                    div()
                        .flex()
                        .row_dir()
                        .items_center()
                        .gap_2()
                        .child(
                            Button::new("capture-back")
                                .variant(ButtonVariant::Secondary)
                                .w(px(32.))
                                .px(px(0.))
                                .title(t("annotate.library.back"))
                                .on_click(move |_, _, cx| {
                                    let _ = back.update(cx, |this, cx| this.close(cx));
                                })
                                .child(icon("chevron-left").size(px(16.))),
                        )
                        .child(SegmentedControl::new(
                            "capture-stage",
                            vec![
                                ("sheet".into(), t("annotate.library.contactSheet")),
                                ("keyframe".into(), t("annotate.library.keyframe")),
                            ],
                            match self.stage {
                                Stage::Sheet => "sheet",
                                Stage::Keyframe => "keyframe",
                            },
                            move |id, _, cx| {
                                let stage = if id.as_ref() == "sheet" {
                                    Stage::Sheet
                                } else {
                                    Stage::Keyframe
                                };
                                let _ = tabs.update(cx, |this, cx| {
                                    this.stage = stage;
                                    cx.notify();
                                });
                            },
                        )),
                )
                .meta(meta),
        )
    }

    fn actions(&self, item: &Item, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let reveal_dir = item.dir.clone();
        let copy = cx.entity().downgrade();
        vec![
            Button::new("capture-reveal")
                .variant(ButtonVariant::Secondary)
                .w(px(32.))
                .px(px(0.))
                .title(t("annotate.library.showInFinder"))
                .on_click(move |_, _, _| {
                    let _ = crate::annotate::handoff::open_path(&reveal_dir);
                })
                .child(icon("folder-open").size(px(14.)))
                .into_any_element(),
            self.export_button(item, cx),
            Button::new("capture-copy")
                .gap(px(6.))
                .on_click(move |_, _, cx| {
                    let _ = copy.update(cx, |this, cx| this.copy(cx));
                })
                .child(icon(if self.copied { "check" } else { "copy" }).size(px(14.)))
                .child(if self.copied {
                    t("annotate.library.copied")
                } else {
                    t("annotate.library.copy")
                })
                .into_any_element(),
        ]
    }

    fn card(&self, index: usize, item: &Item, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        let open = item.clone();
        div()
            .id(("capture-card", index))
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .p(px(8.))
            .rounded(radius::CARD)
            .bg(p.card)
            .border_1()
            .border_color(p.line)
            .cursor_pointer()
            .hover(|s| s.bg(p.text.a(if p.is_dark { 0.1 } else { 0.06 })))
            .keyboard_focus(cx)
            .on_click(cx.listener(move |this, _, _, cx| this.open_item(open.clone(), cx)))
            .child(
                div()
                    .relative()
                    .w_full()
                    .h(px(132.))
                    .rounded(px(10.))
                    .overflow_hidden()
                    .bg(p.text.a(0.06))
                    .children(item.thumbnail.clone().map(|path| {
                        img(path)
                            .absolute()
                            .inset_0()
                            .size_full()
                            .object_fit(ObjectFit::Cover)
                            .into_any_element()
                    }))
                    .child(
                        div()
                            .absolute()
                            .bottom(px(8.))
                            .right(px(8.))
                            .h(px(22.))
                            .px(px(8.))
                            .rounded_full()
                            .flex()
                            .items_center()
                            .bg(gpui::rgba(0x16161ab8))
                            .border_1()
                            .border_color(gpui::white().a(0.2))
                            .text_px(11.)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(gpui::white())
                            .child(item.duration.clone()),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .px(px(4.))
                    .pt(px(9.))
                    .pb(px(2.))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_px(13.)
                            .font_weight(FontWeight::SEMIBOLD)
                            .truncate()
                            .child(item.title.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .row_dir()
                            .gap_2()
                            .text_px(11.5)
                            .text_color(p.mid_gray)
                            .child(item.when())
                            .when(item.marks > 0, |el| {
                                el.child(t_count("annotate.capsule.marks", item.marks as i64, &[]))
                            }),
                    ),
            )
            .into_any_element()
    }

    fn render_library(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some(items) = self.items.clone() else {
            return div().into_any_element();
        };
        if items.is_empty() {
            return div()
                .w_full()
                .py_16()
                .flex()
                .flex_col()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .text_px(15.)
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(t("annotate.library.empty")),
                )
                .child(empty_hint(cx))
                .into_any_element();
        }
        let rows: Vec<AnyElement> = items
            .chunks(COLUMNS)
            .enumerate()
            .map(|(row, chunk)| {
                let mut cards: Vec<AnyElement> = chunk
                    .iter()
                    .enumerate()
                    .map(|(column, item)| self.card(row * COLUMNS + column, item, cx))
                    .collect();
                while cards.len() < COLUMNS {
                    cards.push(div().flex_1().into_any_element());
                }
                div()
                    .w_full()
                    .flex()
                    .row_dir()
                    .gap(px(14.))
                    .children(cards)
                    .into_any_element()
            })
            .collect();
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(14.))
            .children(rows)
            .into_any_element()
    }

    fn render_stage(&self, item: &Item, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        let (image, aspect) = match self.stage {
            Stage::Sheet => (item.sheet.clone(), item.sheet_aspect),
            Stage::Keyframe => (
                item.rows.get(self.keyframe).map(|row| row.path.clone()),
                item.row_aspects.get(self.keyframe).copied().unwrap_or(1.6),
            ),
        };
        div()
            .relative()
            .size_full()
            .child(
                div()
                    .id("capture-stage")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.stage_scroll)
                    .p(px(14.))
                    .child(
                        div()
                            .relative()
                            .w_full()
                            .rounded(px(12.))
                            .overflow_hidden()
                            .border_1()
                            .border_color(p.line)
                            .map(|mut el| {
                                el.style().aspect_ratio = Some(aspect);
                                el
                            })
                            .children(image.map(|path| {
                                img(path)
                                    .image_cache(&self.full_images)
                                    .absolute()
                                    .inset_0()
                                    .size_full()
                                    .object_fit(ObjectFit::Contain)
                                    .into_any_element()
                            })),
                    ),
            )
            .vertical_scrollbar(&self.stage_scroll)
            .into_any_element()
    }

    fn render_timeline(&self, item: &Item, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        let rows: Vec<AnyElement> = item
            .rows
            .iter()
            .enumerate()
            .map(|(i, row)| {
                let selected = self.stage == Stage::Keyframe && self.keyframe == i;
                div()
                    .id(("capture-keyframe", i))
                    .flex()
                    .row_dir()
                    .gap(px(10.))
                    .px(px(10.))
                    .py(px(9.))
                    .rounded(radius::ROW)
                    .border_1()
                    .cursor_pointer()
                    .when(selected, |el| {
                        el.bg(p.accent.a(0.16)).border_color(p.accent.a(0.3))
                    })
                    .when(!selected, |el| {
                        el.border_color(gpui::transparent_black())
                            .hover(|s| s.bg(p.card))
                    })
                    .keyboard_focus(cx)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.stage = Stage::Keyframe;
                        this.keyframe = i;
                        cx.notify();
                    }))
                    .child(
                        div()
                            .w(px(40.))
                            .flex_none()
                            .flex()
                            .flex_col()
                            .text_px(12.)
                            .font_weight(FontWeight::BOLD)
                            .child(format!("#{}", row.index))
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.mid_gray)
                                    .child(row.clock.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(3.))
                            .when(!row.action.is_empty(), |el| {
                                el.child(
                                    div().flex().row_dir().child(
                                        div()
                                            .px(px(7.))
                                            .rounded(px(8.))
                                            .text_px(11.5)
                                            .when(row.mark, |el| {
                                                el.bg(p.ink.a(0.16)).text_color(p.ink)
                                            })
                                            .when(!row.mark, |el| {
                                                el.bg(p.text.a(0.08)).text_color(p.mid_gray)
                                            })
                                            .truncate()
                                            .child(row.action.clone()),
                                    ),
                                )
                            })
                            .children(row.said.clone().map(|said| {
                                div()
                                    .text_px(13.)
                                    .line_height(px(18.))
                                    .child(format!("“{said}”"))
                            })),
                    )
                    .into_any_element()
            })
            .collect();
        crate::ui::shell::inspector(
            "capture-timeline",
            INSPECTOR_WIDTH,
            self.actions(item, cx),
            div()
                .relative()
                .size_full()
                .child(
                    div()
                        .id("capture-timeline")
                        .size_full()
                        .overflow_y_scroll()
                        .track_scroll(&self.timeline_scroll)
                        .px(px(8.))
                        .py(px(12.))
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .px(px(10.))
                                .pb(px(6.))
                                .xs_text()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.mid_gray)
                                .child(t("annotate.library.timeline")),
                        )
                        .children(rows),
                )
                .vertical_scrollbar(&self.timeline_scroll),
        )
    }
}

impl super::Page for Captures {
    fn toolbar(&mut self, cx: &mut Context<Self>) -> Toolbar {
        if let Some(toolbar) = self.capture_toolbar(cx) {
            return toolbar;
        }
        Toolbar::new()
            // Round and icon-only, like the folder button in Dictate's History inspector.
            .action(
                Button::new("captures-folder")
                    .variant(ButtonVariant::Secondary)
                    .title(t("annotate.library.folder"))
                    .w(CONTROL_HEIGHT)
                    .px(px(0.))
                    .child(icon("folder-open").size(px(13.)))
                    .on_click(|_, _, _| crate::annotate::handoff::show_captures()),
            )
            .action(
                Button::new("captures-record")
                    .variant(ButtonVariant::Live)
                    .gap(rems(0.375))
                    .pe(px(13.5))
                    .on_click(|_, _, _| {
                        crate::annotate::coordinator::menu(
                            crate::annotate::coordinator::MenuAction::ChooseTarget,
                        )
                    })
                    .child(div().size(rems(0.5)).rounded_full().bg(gpui::white()))
                    .child(t("annotate.library.record")),
            )
    }

    fn inspector(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let item = self.open.clone()?;
        Some(self.render_timeline(&item, cx))
    }

    fn layout(&self, _cx: &App) -> PageLayout {
        if self.open.is_some() {
            PageLayout::Fill
        } else {
            PageLayout::Padded
        }
    }
}

fn png_aspect(path: &Path) -> f32 {
    match image::image_dimensions(path) {
        Ok((width, height)) if width > 0 && height > 0 => width as f32 / height as f32,
        _ => 1.6,
    }
}

impl Render for Captures {
    fn render(&mut self, _window: &mut gpui::Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.take_pending(cx);
        if let Some(item) = self.open.clone() {
            return self.render_stage(&item, cx);
        }
        self.render_library(cx)
    }
}
