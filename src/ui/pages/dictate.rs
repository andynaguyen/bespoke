use gpui::{App, Context, Entity, Window, prelude::*};

use crate::i18n::t;
use crate::ui::components::SegmentedControl;
use crate::ui::shell::Toolbar;

use super::PageLayout;
use super::history::HistoryPage;
use super::style_board::StyleBoard;

enum Tab {
    Style(Entity<StyleBoard>),
    History(Entity<HistoryPage>),
}

pub struct DictatePage {
    tab: Tab,
}

impl DictatePage {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            tab: Tab::Style(cx.new(|cx| StyleBoard::new(window, cx))),
        }
    }

    pub fn select_tab(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        match (id, &self.tab) {
            ("history", Tab::History(_)) => {}
            ("history", _) => self.tab = Tab::History(cx.new(HistoryPage::new)),
            (_, Tab::Style(_)) => {}
            _ => self.tab = Tab::Style(cx.new(|cx| StyleBoard::new(window, cx))),
        }
        cx.notify();
    }
}

impl super::Page for DictatePage {
    fn toolbar(&mut self, cx: &mut Context<Self>) -> Toolbar {
        let entity = cx.entity().downgrade();
        let tab_id = match self.tab {
            Tab::Style(_) => "style",
            Tab::History(_) => "history",
        };
        let toolbar = Toolbar::new().tabs(SegmentedControl::new(
            "dictate-tabs",
            vec![
                ("style".into(), t("settings.dictionary.tabs.style")),
                ("history".into(), t("settings.dictionary.tabs.history")),
            ],
            tab_id,
            move |id, window, cx| {
                let id = id.to_string();
                let _ = entity.update(cx, |this, cx| this.select_tab(&id, window, cx));
            },
        ));
        match &self.tab {
            Tab::Style(_) => toolbar,
            Tab::History(history) => history.read(cx).toolbar_actions(toolbar),
        }
    }

    fn inspector(&mut self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        match &self.tab {
            Tab::Style(_) => None,
            Tab::History(history) => history.update(cx, |history, cx| history.inspector(cx)),
        }
    }

    fn layout(&self, _cx: &App) -> PageLayout {
        match self.tab {
            Tab::Style(_) => PageLayout::Padded,
            Tab::History(_) => PageLayout::Fill,
        }
    }
}

impl Render for DictatePage {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        match &self.tab {
            Tab::Style(style) => style.clone().into_any_element(),
            Tab::History(history) => history.clone().into_any_element(),
        }
    }
}
