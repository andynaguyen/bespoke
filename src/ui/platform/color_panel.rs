use std::ptr::NonNull;

use gpui::{App, ForegroundExecutor};
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2_app_kit::{
    NSColor, NSColorPanel, NSColorPanelColorDidChangeNotification, NSColorPanelMode, NSColorSpace,
};
use objc2_foundation::{NSNotification, NSNotificationCenter};

use crate::settings::AgentColor;

/// The macOS color panel, open until this is dropped.
pub struct ColorPanel {
    panel: Retained<NSColorPanel>,
    observer: Retained<ProtocolObject<dyn NSObjectProtocol>>,
    main_thread: ForegroundExecutor,
}

impl ColorPanel {
    /// Opens the panel on its color wheel. AppKit calls `changed` on the main thread for each
    /// color picked, sometimes while GPUI holds the app, so it must not touch the app.
    pub fn open(
        color: AgentColor,
        changed: impl Fn(AgentColor) + 'static,
        cx: &App,
    ) -> Option<Self> {
        let panel = NSColorPanel::sharedColorPanel(MainThreadMarker::new()?);
        panel.setShowsAlpha(false);
        panel.setContinuous(true);
        panel.setMode(NSColorPanelMode::Wheel);
        panel.setColor(&ns_color(color));
        let picked = panel.clone();
        let block = block2::RcBlock::new(move |_: NonNull<NSNotification>| {
            if let Some(color) = agent_color(&picked.color()) {
                changed(color);
            }
        });
        // SAFETY: AppKit posts this notification on the main thread, and without a queue the
        // block runs on the thread that posts, so it never leaves the main thread.
        let observer = unsafe {
            NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
                Some(NSColorPanelColorDidChangeNotification),
                Some(&panel),
                None,
                &block,
            )
        };
        let this = Self {
            panel,
            observer,
            main_thread: cx.foreground_executor().clone(),
        };
        this.bring_forward();
        Some(this)
    }

    /// Runs on the next main-thread turn, as in `show_window`.
    pub fn bring_forward(&self) {
        let panel = self.panel.clone();
        self.main_thread
            .spawn(async move { panel.makeKeyAndOrderFront(None) })
            .detach();
    }

    pub fn show_color(&self, color: AgentColor) {
        self.panel.setColor(&ns_color(color));
    }
}

impl Drop for ColorPanel {
    fn drop(&mut self) {
        let observer: &ProtocolObject<dyn NSObjectProtocol> = &self.observer;
        // SAFETY: `observer` is what `addObserverForName` returned.
        unsafe { NSNotificationCenter::defaultCenter().removeObserver(observer.as_ref()) };
        let panel = self.panel.clone();
        self.main_thread
            .spawn(async move { panel.orderOut(None) })
            .detach();
    }
}

fn ns_color(AgentColor(channels): AgentColor) -> Retained<NSColor> {
    let [red, green, blue] = channels.map(|channel| f64::from(channel) / 255.);
    NSColor::colorWithSRGBRed_green_blue_alpha(red, green, blue, 1.)
}

fn agent_color(color: &NSColor) -> Option<AgentColor> {
    let color = color.colorUsingColorSpace(&NSColorSpace::sRGBColorSpace())?;
    let channels = [
        color.redComponent(),
        color.greenComponent(),
        color.blueComponent(),
    ];
    Some(AgentColor(
        channels.map(|channel| (channel.clamp(0., 1.) * 255.).round() as u8),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_color_survives_the_panel() {
        for color in [AgentColor::default(), AgentColor([0, 128, 255])] {
            assert_eq!(agent_color(&ns_color(color)), Some(color));
        }
    }
}
