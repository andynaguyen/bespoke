use gpui::{AnyElement, Context, Entity, Window, div, prelude::*};

use crate::annotate::mcp;
use crate::app_handle::AppHandle;
use crate::i18n::t;
use crate::settings::McpReach;
use crate::ui::components::{ButtonVariant, SettingContainer, SettingsGroup};
use crate::ui::stores::SettingsStore;
use crate::ui::theme::palette;
use crate::ui::toast;

use super::agent_access::{self, AgentAccess};
use super::annotate::icon_button;

pub struct McpPage {
    access: Entity<AgentAccess>,
}

impl McpPage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        cx.observe(&SettingsStore::global(cx), |_, _, cx| cx.notify())
            .detach();
        let access = cx.new(AgentAccess::new);
        cx.observe(&access, |_, _, cx| cx.notify()).detach();
        Self { access }
    }

    fn rows(&self, cx: &Context<Self>) -> Vec<AnyElement> {
        let p = palette(cx);
        let reach = agent_access::reach(cx);
        let server = self.access.read(cx);
        let access = SettingContainer::new(t("mcp.access.title"))
            .description(server.description(reach))
            .child(agent_access::reach_control("mcp-reach", cx))
            .into_any_element();
        if reach == McpReach::Off {
            return vec![access];
        }
        let waiting = !server.can_copy(reach);
        let agents = SettingContainer::new(t("mcp.agents.title"))
            .description(match reach {
                McpReach::Tailnet => t("mcp.agents.tailnet"),
                _ => t("mcp.agents.local"),
            })
            .child(
                div()
                    .flex()
                    .gap_2()
                    .text_color(p.text)
                    .child(agent_access::claude_button("mcp-copy-claude").disabled(waiting))
                    .child(agent_access::codex_button("mcp-copy-codex").disabled(waiting))
                    .when(reach == McpReach::Local, |row| {
                        row.child(
                            icon_button("mcp-copy-ssh", "copy", t("mcp.agents.ssh"))
                                .variant(ButtonVariant::Ghost)
                                .on_click(|_, _, cx| {
                                    agent_access::copy(Ok(mcp::ssh_forward()), cx);
                                }),
                        )
                    }),
            )
            .into_any_element();
        let token = SettingContainer::new(t("mcp.token.title"))
            .description(t("mcp.token.description"))
            .child(div().text_color(p.text).child(
                icon_button("mcp-renew-token", "refresh-cw", t("mcp.token.renew")).on_click(
                    |_, _, cx| match mcp::renew_token(AppHandle::global()) {
                        Ok(()) => toast::info(t("mcp.token.renewed"), cx),
                        Err(error) => {
                            log::error!("Renewing the Agent Access token failed: {error:#}");
                            toast::error(t("mcp.token.failed"), cx);
                        }
                    },
                ),
            ))
            .into_any_element();
        vec![access, agents, token]
    }
}

impl super::Page for McpPage {}

impl Render for McpPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .w_full()
            .flex()
            .flex_col()
            .child(SettingsGroup::new().children(self.rows(cx)))
    }
}
