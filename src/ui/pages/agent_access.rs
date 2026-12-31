//! Agent Access, which both the MCP page and Collaborate's setup turn on and copy the setup for.

use std::net::Ipv4Addr;
use std::time::Duration;

use gpui::{App, Context, ElementId, SharedString, Task, prelude::*};

use crate::annotate::mcp;
use crate::app_handle::AppHandle;
use crate::i18n::{t, t_with};
use crate::settings::McpReach;
use crate::ui::components::{Button, SegmentedControl};
use crate::ui::stores::SettingsStore;
use crate::ui::toast;

use super::annotate::icon_button;
use super::rows;

const SETTING: &str = "annotate_mcp_reach";
const POLL: Duration = Duration::from_millis(500);
const REACHES: [McpReach; 3] = [McpReach::Off, McpReach::Local, McpReach::Tailnet];

fn reach_id(reach: McpReach) -> &'static str {
    match reach {
        McpReach::Off => "off",
        McpReach::Local => "local",
        McpReach::Tailnet => "tailnet",
    }
}

/// The server as it is now, read again every half second.
pub struct AgentAccess {
    status: mcp::Status,
    tailscale: Option<Ipv4Addr>,
    _poll: Task<()>,
}

impl AgentAccess {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let poll = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL).await;
                let (status, tailscale) = (mcp::status(), mcp::tailscale_address());
                let updated = this.update(cx, |this, cx| {
                    if this.status != status || this.tailscale != tailscale {
                        this.status = status;
                        this.tailscale = tailscale;
                        cx.notify();
                    }
                });
                if updated.is_err() {
                    break;
                }
            }
        });
        Self {
            status: mcp::status(),
            tailscale: mcp::tailscale_address(),
            _poll: poll,
        }
    }

    pub fn description(&self, reach: McpReach) -> SharedString {
        let port = &mcp::PORT;
        if let (mcp::Status::Failed(error), McpReach::Local | McpReach::Tailnet) =
            (&self.status, reach)
        {
            return t_with("mcp.access.failed", &[("error", error)]);
        }
        match (reach, self.tailscale) {
            (McpReach::Off, _) => t_with("mcp.access.off", &[("port", port)]),
            (McpReach::Local, _) => t_with("mcp.access.local", &[("port", port)]),
            (McpReach::Tailnet, Some(address)) => t_with(
                "mcp.access.tailnet",
                &[("address", &address), ("port", port)],
            ),
            (McpReach::Tailnet, None) => t_with("mcp.access.tailnetWaiting", &[("port", port)]),
        }
    }

    /// Whether there is a setup to copy.
    pub fn can_copy(&self, reach: McpReach) -> bool {
        match reach {
            McpReach::Off => false,
            McpReach::Local => true,
            McpReach::Tailnet => self.tailscale.is_some(),
        }
    }
}

pub fn reach(cx: &App) -> McpReach {
    SettingsStore::get(cx).annotate_mcp_reach
}

pub fn reach_control(id: &'static str, cx: &App) -> impl IntoElement {
    let options = REACHES
        .iter()
        .map(|&reach| {
            let id = reach_id(reach);
            let label = t(&format!("mcp.access.options.{id}"));
            (SharedString::from(id), label)
        })
        .collect();
    SegmentedControl::new(id, options, reach_id(reach(cx)), |id, _, cx| {
        let Some(&reach) = REACHES
            .iter()
            .find(|&&reach| reach_id(reach) == id.as_ref())
        else {
            return;
        };
        rows::set(
            cx,
            SETTING,
            move |s| s.annotate_mcp_reach = reach,
            move |app| mcp::set_reach(app, reach),
        );
    })
}

pub fn claude_button(id: impl Into<ElementId>) -> Button {
    icon_button(id, "copy", t("mcp.agents.claudeCode"))
        .on_click(|_, _, cx| copy(mcp::claude_command(AppHandle::global()), cx))
}

pub fn codex_button(id: impl Into<ElementId>) -> Button {
    icon_button(id, "copy", t("mcp.agents.codex"))
        .on_click(|_, _, cx| copy(mcp::codex_config(AppHandle::global()), cx))
}

pub fn copy(text: anyhow::Result<String>, cx: &mut App) {
    let copied = text
        .map_err(|error| format!("{error:#}"))
        .and_then(|text| AppHandle::global().clipboard().write_text(text));
    match copied {
        Ok(()) => toast::info(t("mcp.copied"), cx),
        Err(error) => {
            log::error!("Copying for an agent failed: {error}");
            toast::error(t("mcp.copyFailed"), cx);
        }
    }
}
