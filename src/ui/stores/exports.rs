use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui::{App, AppContext, Context, Entity, Global};

use crate::annotate::export;
use crate::i18n::t;
use crate::ui::toast;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Export {
    Choosing,
    Percent(u8),
    Done,
}

pub struct ExportStore {
    exports: HashMap<PathBuf, Export>,
}

struct GlobalExportStore(Entity<ExportStore>);

impl Global for GlobalExportStore {}

impl ExportStore {
    pub fn init(cx: &mut App) {
        let store = cx.new(|_| Self {
            exports: HashMap::new(),
        });
        cx.set_global(GlobalExportStore(store));
    }

    pub fn global(cx: &App) -> Entity<Self> {
        cx.global::<GlobalExportStore>().0.clone()
    }

    pub fn get(&self, dir: &Path) -> Option<Export> {
        self.exports.get(dir).copied()
    }

    /// Asks where to save the video of the capture in `dir`, exports it there, then shows it in
    /// Finder if Bespoke is still in front. Does nothing while that capture is already exporting.
    pub fn start(&mut self, dir: PathBuf, created_at_ms: u64, cx: &mut Context<Self>) {
        if matches!(self.get(&dir), Some(Export::Choosing | Export::Percent(_))) {
            return;
        }
        let folder = dirs::download_dir()
            .or_else(dirs::home_dir)
            .unwrap_or_default();
        let chosen = cx.prompt_for_new_path(&folder, Some(&export::suggested_name(created_at_ms)));
        self.set(&dir, Some(Export::Choosing), cx);
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(out))) = chosen.await else {
                let _ = this.update(cx, |this, cx| this.set(&dir, None, cx));
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.set(&dir, Some(Export::Percent(0)), cx);
            });
            let (sender, percents) = flume::unbounded();
            let source = dir.clone();
            let work = crate::runtime::spawn_blocking(move || {
                export::export_video(&source, &out, |percent| {
                    let _ = sender.send(percent);
                })
            });
            while let Ok(percent) = percents.recv_async().await {
                let _ = this.update(cx, |this, cx| {
                    this.set(&dir, Some(Export::Percent(percent)), cx);
                });
            }
            let saved = work
                .await
                .map_err(anyhow::Error::from)
                .and_then(|saved| saved);
            match saved {
                Ok(path) => {
                    let _ = this.update(cx, |this, cx| {
                        this.set(&dir, Some(Export::Done), cx);
                        // Finder would take the keyboard from whatever app the user moved on to.
                        if cx.active_window().is_some() {
                            cx.reveal_path(&path);
                        }
                    });
                    cx.background_executor().timer(Duration::from_secs(2)).await;
                    let _ = this.update(cx, |this, cx| {
                        if this.get(&dir) == Some(Export::Done) {
                            this.set(&dir, None, cx);
                        }
                    });
                }
                Err(e) => {
                    log::warn!("Exporting {} failed: {e:#}", dir.display());
                    let _ = this.update(cx, |this, cx| {
                        this.set(&dir, None, cx);
                        toast::error(t("annotate.library.exportFailed"), cx);
                    });
                }
            }
        })
        .detach();
    }

    fn set(&mut self, dir: &Path, export: Option<Export>, cx: &mut Context<Self>) {
        match export {
            Some(export) => self.exports.insert(dir.to_path_buf(), export),
            None => self.exports.remove(dir),
        };
        cx.notify();
    }
}
