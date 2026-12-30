//! A board that sorts apps into columns by dragging or clicking them, with a shelf of apps to
//! add below. Writing Style and Allowed Apps are each a `Column` on it.

use std::collections::HashSet;
use std::marker::PhantomData;

use gpui::{
    AnyElement, App, Bounds, Context, Div, Entity, FontWeight, Pixels, SharedString, Stateful,
    Subscription, WeakEntity, Window, canvas, div, prelude::*, px, relative, rems,
};
use gpui_component::input::{InputEvent, InputState};

use crate::apps::InstalledApp;
use crate::i18n::t;
use crate::ui::components::{
    Dropdown, DropdownOption, RowDirection, SegmentedControl, TextField, Typography, icon,
    width_tracker,
};
use crate::ui::hover_card::{self, Card};
use crate::ui::stores::SettingsStore;
use crate::ui::theme::{Alpha, palette};
use crate::utils::RunningApp;

const MIN_WIDTH_FOR_COLUMNS: f32 = 520.;
const SHELF_MAX_HEIGHT: f32 = 196.;
const REMOVE: &str = "remove";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoardApp {
    pub bundle_id: String,
    pub name: String,
}

/// The chip for every app that isn't on the board.
pub struct DefaultChip {
    pub label: SharedString,
    /// A smaller line under the label.
    pub note: Option<SharedString>,
    /// The title and text that show while the pointer is on it, when it can move to another
    /// column. `None` fixes it in place.
    pub movable: Option<(SharedString, SharedString)>,
}

/// A column of a board, which holds the apps that share one setting.
pub trait Column: Copy + PartialEq + 'static {
    /// Starts the board's element ids.
    const BOARD: &'static str;
    /// Every column, from left to right.
    const ALL: &'static [Self];

    /// Names the column in element ids and menu values. Never `remove`.
    fn key(self) -> &'static str;
    /// Its name in an app's menu.
    fn name(self) -> SharedString;
    /// What it shows above its apps.
    fn header(self, cx: &App) -> Vec<AnyElement>;
    /// What the board shows above its columns.
    fn intro(cx: &App) -> AnyElement;
    fn remove_label() -> SharedString;
    /// What an empty shelf says.
    fn none_left() -> SharedString;

    fn default_chip() -> DefaultChip;
    /// The column that holds the default chip.
    fn of_default(cx: &App) -> Self;
    fn move_default(self, cx: &mut App);

    /// The apps on the board, each with its column.
    fn placed(cx: &App) -> Vec<(BoardApp, Self)>;
    fn place(self, app: &BoardApp, cx: &mut App);
    fn remove(app: &BoardApp, cx: &mut App);

    /// Changes how what's under the pointer looks during a drag.
    fn style_preview(preview: Div, _cx: &App) -> Div {
        preview
    }

    /// Whether the app gets a lock, because a column refuses it.
    fn locked(app: &BoardApp) -> bool {
        Self::ALL.iter().any(|column| column.refuses(app).is_some())
    }
    /// Why `app` can't go in this column. `None` when it can.
    fn refuses(self, _app: &BoardApp) -> Option<SharedString> {
        None
    }
}

fn from_key<C: Column>(key: &str) -> Option<C> {
    C::ALL.iter().copied().find(|column| column.key() == key)
}

#[derive(Clone, Debug, PartialEq)]
enum Dragged {
    Default,
    App { app: BoardApp, placed: bool },
}

impl Dragged {
    fn place<C: Column>(&self, column: C, cx: &mut App) {
        if self.refused_by(column).is_some() {
            return;
        }
        match self {
            Dragged::Default if C::of_default(cx) != column => column.move_default(cx),
            Dragged::Default => {}
            Dragged::App { app, .. } => {
                let there = |(placed, at): &(BoardApp, C)| {
                    placed.bundle_id == app.bundle_id && *at == column
                };
                if !C::placed(cx).iter().any(there) {
                    column.place(app, cx);
                }
            }
        }
    }

    fn remove<C: Column>(&self, cx: &mut App) {
        if let Dragged::App { app, placed: true } = self {
            C::remove(app, cx);
        }
    }

    fn removable(&self) -> bool {
        matches!(self, Dragged::App { placed: true, .. })
    }

    fn refused_by<C: Column>(&self, column: C) -> Option<SharedString> {
        column.refuses(self.app()?)
    }

    fn locked<C: Column>(&self) -> bool {
        self.app().is_some_and(C::locked)
    }

    fn label<C: Column>(&self) -> SharedString {
        match self {
            Dragged::Default => C::default_chip().label,
            Dragged::App { app, .. } => app.name.clone().into(),
        }
    }

    fn key(&self) -> &str {
        self.app().map_or("default", |app| &app.bundle_id)
    }

    fn app(&self) -> Option<&BoardApp> {
        match self {
            Dragged::Default => None,
            Dragged::App { app, .. } => Some(app),
        }
    }
}

fn app_icon(dragged: &Dragged, size: Pixels, cx: &App) -> AnyElement {
    let p = palette(cx);
    let Some(app) = dragged.app() else {
        return div()
            .size(size)
            .flex_none()
            .rounded(size * 0.25)
            .bg(p.accent)
            .flex()
            .items_center()
            .justify_center()
            .child(
                icon("app-window")
                    .size(size * 0.62)
                    .text_color(p.accent_contrast),
            )
            .into_any_element();
    };
    crate::ui::app_icons::app_icon(Some(&app.bundle_id), &app.name, size, cx)
}

fn lock(cx: &App) -> AnyElement {
    icon("lock")
        .size(px(11.))
        .flex_none()
        .text_color(palette(cx).text.a(0.45))
        .into_any_element()
}

struct DragPreview<C> {
    dragged: Dragged,
    board: PhantomData<C>,
}

impl<C: Column> Render for DragPreview<C> {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let preview = div()
            .flex()
            .row_dir()
            .items_center()
            .gap_2()
            .px(px(8.))
            .py(px(5.))
            .rounded(px(8.))
            .bg(p.card)
            .border_1()
            .border_color(p.accent.a(0.6))
            .shadow_lg()
            .text_px(12.5);
        C::style_preview(preview, cx)
            .child(app_icon(&self.dragged, px(18.), cx))
            .child(self.dragged.label::<C>())
            .when(self.dragged.locked::<C>(), |el| el.child(lock(cx)))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Shelf {
    Open,
    All,
}

impl Shelf {
    fn id(self) -> &'static str {
        match self {
            Shelf::Open => "open",
            Shelf::All => "all",
        }
    }
}

pub struct AppBoard<C> {
    shelf: Shelf,
    search: Entity<InputState>,
    installed: Vec<InstalledApp>,
    running: Vec<RunningApp>,
    loaded: bool,
    width: Pixels,
    default_hovered: bool,
    default_bounds: Bounds<Pixels>,
    /// What was last picked up. It's in the air only while GPUI has a drag.
    dragged: Option<Dragged>,
    columns: PhantomData<C>,
    _subscriptions: Vec<Subscription>,
}

impl<C: Column> AppBoard<C> {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let store = SettingsStore::global(cx);
        let search =
            cx.new(|cx| InputState::new(window, cx).placeholder(t("settings.style.shelf.search")));
        let subscriptions = vec![
            cx.observe(&store, |_, _, cx| cx.notify()),
            cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
        ];
        cx.spawn(async move |this, cx| {
            let installed = crate::runtime::spawn_blocking(crate::apps::installed_apps).await;
            let _ = this.update(cx, |this, cx| {
                this.installed = installed.unwrap_or_default();
                this.loaded = true;
                cx.notify();
            });
        })
        .detach();
        Self {
            shelf: Shelf::Open,
            search,
            installed: Vec::new(),
            running: crate::utils::running_apps(),
            loaded: false,
            width: px(0.),
            default_hovered: false,
            default_bounds: Bounds::default(),
            dragged: None,
            columns: PhantomData,
            _subscriptions: subscriptions,
        }
    }

    fn select_shelf(&mut self, id: &str, cx: &mut Context<Self>) {
        self.shelf = match id {
            "all" => Shelf::All,
            _ => Shelf::Open,
        };
        if self.shelf == Shelf::Open {
            self.running = crate::utils::running_apps();
        }
        cx.notify();
    }

    fn shelf_apps(&self, cx: &App) -> Vec<BoardApp> {
        let query = self.search.read(cx).value().trim().to_lowercase();
        let placed: HashSet<String> = C::placed(cx)
            .into_iter()
            .map(|(app, _)| app.bundle_id)
            .collect();
        let apps: Vec<BoardApp> = match self.shelf {
            Shelf::Open => self
                .running
                .iter()
                .map(|app| BoardApp {
                    bundle_id: app.bundle_id.clone(),
                    name: app.name.clone(),
                })
                .collect(),
            Shelf::All => self
                .installed
                .iter()
                .map(|app| BoardApp {
                    bundle_id: app.bundle_id.clone(),
                    name: app.name.clone(),
                })
                .collect(),
        };
        apps.into_iter()
            .filter(|app| !placed.contains(&app.bundle_id))
            .filter(|app| app.bundle_id != crate::app_handle::APP_IDENTIFIER)
            .filter(|app| query.is_empty() || app.name.to_lowercase().contains(&query))
            .collect()
    }

    fn menu(
        id: SharedString,
        dragged: Dragged,
        current: Option<C>,
        body: impl FnOnce(bool, &App) -> AnyElement + 'static,
    ) -> Dropdown {
        let mut options: Vec<DropdownOption> = C::ALL
            .iter()
            .filter(|column| dragged.refused_by(**column).is_none())
            .map(|column| DropdownOption::new(column.key(), column.name()))
            .collect();
        if dragged.removable() {
            options.push(DropdownOption::new(REMOVE, C::remove_label()));
        }
        Dropdown::new(id, options)
            .selected(current.map(C::key))
            .menu_width(rems(11.))
            .trigger(body)
            .on_select(move |value, _, cx| match from_key::<C>(value) {
                Some(column) => dragged.place(column, cx),
                None if value.as_ref() == REMOVE => dragged.remove::<C>(cx),
                None => {}
            })
    }

    /// Lets the pointer pick `el` up.
    fn draggable(el: Stateful<Div>, dragged: Dragged, entity: WeakEntity<Self>) -> Stateful<Div> {
        el.on_drag(dragged, move |dragged, _, _, cx| {
            let _ = entity.update(cx, |this, cx| {
                this.dragged = Some(dragged.clone());
                cx.notify();
            });
            cx.new(|_| DragPreview {
                dragged: dragged.clone(),
                board: PhantomData::<C>,
            })
        })
    }

    fn chip(&self, dragged: Dragged, current: C, entity: WeakEntity<Self>, cx: &App) -> AnyElement {
        let key = dragged.key().to_string();
        let is_default = dragged == Dragged::Default;
        let default = C::default_chip();
        let movable = !is_default || default.movable.is_some();
        let note = default.note.filter(|_| is_default);
        let locked = dragged.locked::<C>();
        let label = dragged.label::<C>();
        let icon_el = app_icon(&dragged, px(18.), cx);
        let body = move |open: bool, cx: &App| {
            let p = palette(cx);
            div()
                .flex()
                .row_dir()
                .items_center()
                .gap_2()
                .px(px(8.))
                .py(px(5.))
                .rounded(px(8.))
                .border_1()
                .text_px(12.5)
                .when(is_default, |el| {
                    el.bg(p.accent.a(if p.is_dark { 0.18 } else { 0.1 }))
                        .border_color(p.accent.a(0.5))
                })
                .when(!is_default, |el| {
                    el.bg(p.background.a(0.6)).border_color(p.line)
                })
                .when(open, |el| el.border_color(p.accent.a(0.7)))
                .when(movable, |el| {
                    el.hover(|s| s.border_color(p.mid_gray.a(0.5)))
                })
                .child(icon_el)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(label)
                        .children(note.map(|note| {
                            div()
                                .text_px(11.)
                                .text_color(p.text.a(0.65))
                                .truncate()
                                .child(note)
                        })),
                )
                .when(locked, |el| el.child(lock(cx)))
                .when(is_default && movable, |el| {
                    el.child(
                        icon("info")
                            .size(px(13.))
                            .flex_none()
                            .text_color(p.text.a(0.45)),
                    )
                })
                .into_any_element()
        };
        let chip = div().id(SharedString::from(format!("chip-{key}"))).w_full();
        if !movable {
            return chip.child(body(false, cx)).into_any_element();
        }
        Self::draggable(chip, dragged.clone(), entity.clone())
            .when(is_default, |el| {
                let hover = entity.clone();
                el.relative()
                    .on_hover(move |hovered, _, cx| {
                        let hovered = *hovered;
                        let _ = hover.update(cx, |this, cx| {
                            if this.default_hovered != hovered {
                                this.default_hovered = hovered;
                                cx.notify();
                            }
                        });
                    })
                    .child(
                        canvas(
                            move |bounds, _, cx| {
                                let _ = entity.update(cx, |this, _| this.default_bounds = bounds);
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .size_full(),
                    )
            })
            .child(Self::menu(
                SharedString::from(format!("chip-menu-{key}")),
                dragged,
                Some(current),
                body,
            ))
            .into_any_element()
    }

    fn column(&self, column: C, wide: bool, entity: &WeakEntity<Self>, cx: &App) -> AnyElement {
        let p = palette(cx);
        let mut chips: Vec<AnyElement> = Vec::new();
        if C::of_default(cx) == column {
            chips.push(self.chip(Dragged::Default, column, entity.clone(), cx));
        }
        for (app, _) in C::placed(cx).into_iter().filter(|(_, at)| *at == column) {
            let dragged = Dragged::App { app, placed: true };
            chips.push(self.chip(dragged, column, entity.clone(), cx));
        }
        let refusal = self
            .dragged
            .as_ref()
            .filter(|_| cx.has_active_drag())
            .and_then(|dragged| dragged.refused_by(column));
        let refuses = refusal.is_some();
        div()
            .id(SharedString::from(format!(
                "{}-column-{}",
                C::BOARD,
                column.key()
            )))
            .when(wide, |el| el.flex_1().min_w_0())
            .flex()
            .flex_col()
            .gap_2()
            .p(px(12.))
            .rounded(px(10.))
            .bg(p.card)
            .border_1()
            .border_color(p.line)
            .when(refuses, |el| el.opacity(0.55))
            .drag_over::<Dragged>(move |s, dragged, _, cx| {
                let p = palette(cx);
                let color = match dragged.refused_by(column) {
                    Some(_) => p.error,
                    None => p.accent,
                };
                s.border_color(color).bg(color.a(0.08))
            })
            .on_drop(move |dragged: &Dragged, _, cx| dragged.place(column, cx))
            .children(column.header(cx))
            .child(div().flex().flex_col().gap(px(5.)).children(chips))
            .child(
                div()
                    .py(px(6.))
                    .rounded(px(8.))
                    .border_1()
                    .border_dashed()
                    .border_color(p.mid_gray.a(0.3))
                    .flex()
                    .justify_center()
                    .text_px(11.5)
                    .text_color(p.text.a(if refuses { 0.9 } else { 0.4 }))
                    .child(refusal.unwrap_or_else(|| t("settings.style.board.dropHere"))),
            )
            .into_any_element()
    }

    fn tile(&self, app: BoardApp, wide: bool, entity: WeakEntity<Self>, cx: &App) -> AnyElement {
        let p = palette(cx);
        let name: SharedString = app.name.clone().into();
        let dragged = Dragged::App { app, placed: false };
        let key = dragged.key().to_string();
        let icon_el = app_icon(&dragged, px(28.), cx);
        let locked = dragged.locked::<C>();
        let tile = div()
            .id(SharedString::from(format!("tile-{key}")))
            .w(relative(if wide { 1. / 3. } else { 1. / 2. }))
            .p(px(2.));
        Self::draggable(tile, dragged.clone(), entity)
            .child(Self::menu(
                SharedString::from(format!("tile-menu-{key}")),
                dragged,
                None,
                move |open, cx| {
                    div()
                        .flex()
                        .row_dir()
                        .items_center()
                        .gap(px(9.))
                        .px(px(8.))
                        .py(px(6.))
                        .rounded(px(9.))
                        .border_1()
                        .border_color(gpui::transparent_black())
                        .when(open, |el| el.bg(p.text.a(0.06)).border_color(p.line))
                        .hover(|s| s.bg(p.text.a(0.05)).border_color(p.line))
                        .child(icon_el)
                        .child(div().min_w_0().text_px(12.5).truncate().child(name))
                        .when(locked, |el| el.child(lock(cx)))
                        .into_any_element()
                },
            ))
            .into_any_element()
    }

    fn render_shelf(&self, wide: bool, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        let entity = cx.entity().downgrade();
        let searching = !self.search.read(cx).value().trim().is_empty();
        let tiles: Vec<AnyElement> = self
            .shelf_apps(cx)
            .into_iter()
            .map(|app| self.tile(app, wide, entity.clone(), cx))
            .collect();
        let empty = if !self.loaded && self.shelf == Shelf::All {
            Some(t("settings.style.shelf.loading"))
        } else if tiles.is_empty() && searching {
            Some(t("settings.style.shelf.noMatch"))
        } else if tiles.is_empty() {
            Some(C::none_left())
        } else {
            None
        };
        div()
            .id(SharedString::from(format!("{}-shelf", C::BOARD)))
            .flex()
            .flex_col()
            .gap_3()
            .p(px(12.))
            .rounded(px(10.))
            .bg(p.card.a(0.5))
            .border_1()
            .border_color(p.line)
            .can_drop(|value, _, _| {
                value
                    .downcast_ref::<Dragged>()
                    .is_some_and(Dragged::removable)
            })
            .drag_over::<Dragged>(|s, dragged, _, _| {
                if dragged.removable() {
                    s.border_color(gpui::red().a(0.6)).bg(gpui::red().a(0.06))
                } else {
                    s
                }
            })
            .on_drop(|dragged: &Dragged, _, cx| dragged.remove::<C>(cx))
            .child(
                div()
                    .flex()
                    .row_dir()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .text_px(11.)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.mid_gray)
                            .child(t("settings.style.shelf.title")),
                    )
                    .child(SegmentedControl::new(
                        SharedString::from(format!("{}-shelf-tabs", C::BOARD)),
                        vec![
                            ("open".into(), t("settings.style.shelf.open")),
                            ("all".into(), t("settings.style.shelf.all")),
                        ],
                        self.shelf.id(),
                        move |id, _, cx| {
                            let id = id.to_string();
                            let _ = entity.update(cx, |this, cx| this.select_shelf(&id, cx));
                        },
                    ))
                    .child(div().flex_1())
                    .child(
                        TextField::new(&self.search)
                            .regular_weight()
                            .w(px(170.))
                            .prefix(
                                icon("search")
                                    .size(px(13.))
                                    .text_color(p.mid_gray)
                                    .me(px(6.)),
                            ),
                    ),
            )
            .child(match empty {
                Some(text) => div()
                    .px(px(8.))
                    .py(px(10.))
                    .text_px(12.)
                    .text_color(p.text.a(0.45))
                    .child(text)
                    .into_any_element(),
                None => div()
                    .id(SharedString::from(format!("{}-shelf-tiles", C::BOARD)))
                    .max_h(px(SHELF_MAX_HEIGHT))
                    .overflow_y_scroll()
                    .flex()
                    .row_dir()
                    .flex_wrap()
                    .mx(px(-2.))
                    .children(tiles)
                    .into_any_element(),
            })
            .into_any_element()
    }

    /// Shows what the default chip means while the pointer is on it.
    fn show_default_help(&self, window: &Window, cx: &mut Context<Self>) {
        let Some((title, body)) = C::default_chip().movable else {
            return;
        };
        let hovered = self.default_hovered && window.is_window_active() && !cx.has_active_drag();
        let bounds = self.default_bounds;
        let anchor = Bounds::new(window.bounds().origin + bounds.origin, bounds.size);
        cx.defer(move |cx| {
            if hovered {
                let card = Card {
                    title,
                    rows: Vec::new(),
                    body: Some(body),
                };
                hover_card::show(card, anchor, cx);
            } else {
                hover_card::hide(cx);
            }
        });
    }
}

impl<C: Column> Render for AppBoard<C> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let wide = self.width >= px(MIN_WIDTH_FOR_COLUMNS);
        self.show_default_help(window, cx);
        let entity = cx.entity().downgrade();
        let columns: Vec<AnyElement> = C::ALL
            .iter()
            .map(|column| self.column(*column, wide, &entity, cx))
            .collect();
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_4()
            .child(C::intro(cx))
            .child(
                div()
                    .relative()
                    .flex()
                    .row_dir()
                    .when(!wide, |el| el.flex_col())
                    .gap(px(10.))
                    .children(columns)
                    .child(width_tracker(cx.entity().downgrade(), |this: &mut Self| {
                        &mut this.width
                    })),
            )
            .child(self.render_shelf(wide, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{AppAccess, WritingStyle};

    fn keys_round_trip<C: Column>() {
        for column in C::ALL {
            assert!(from_key::<C>(column.key()) == Some(*column));
        }
        assert!(from_key::<C>(REMOVE).is_none());
    }

    #[test]
    fn column_keys_round_trip() {
        keys_round_trip::<WritingStyle>();
        keys_round_trip::<AppAccess>();
    }

    #[test]
    fn a_sensitive_app_stays_out_of_always() {
        let app = |bundle_id: &str| Dragged::App {
            app: BoardApp {
                bundle_id: bundle_id.into(),
                name: "App".into(),
            },
            placed: false,
        };
        let refused_by = |dragged: &Dragged| -> Vec<AppAccess> {
            let refuses = |column: &AppAccess| dragged.refused_by(*column).is_some();
            AppAccess::ALL.iter().copied().filter(refuses).collect()
        };
        let terminal = app("com.apple.Terminal");
        assert_eq!(refused_by(&terminal), [AppAccess::Always]);
        assert!(terminal.locked::<AppAccess>());
        assert!(!terminal.locked::<WritingStyle>());
        assert_eq!(refused_by(&app("com.apple.Safari")), []);
    }
}
