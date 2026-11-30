use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;

use gpui::{App, AppContext, Context, Entity, Global, SharedString};

use crate::shortcut::BindingResponse;

use crate::app_handle::{AppEvent, AppHandle};
use crate::commands::audio::{AudioDevice, CustomSounds};
use crate::settings::{self, AppSettings};
use crate::ui::event_bus::event_bus;

pub struct SettingsStore {
    app: AppHandle,
    pub settings: AppSettings,
    pub defaults: AppSettings,
    fetching: HashSet<SharedString>,
    writes: WriteQueue<Write>,
    pub audio_devices: Vec<AudioDevice>,
    pub output_devices: Vec<AudioDevice>,
    pub custom_sounds: CustomSounds,
    pub post_process_models: HashMap<String, Vec<String>>,
}

struct Write {
    job: Pin<Box<dyn Future<Output = Result<(), String>> + Send>>,
    on_done: Option<OnDone>,
}

type OnDone = Box<dyn FnOnce(Result<(), String>, &mut App)>;

struct WriteQueue<J> {
    running: HashSet<SharedString>,
    waiting: HashMap<SharedString, VecDeque<J>>,
}

impl<J> Default for WriteQueue<J> {
    fn default() -> Self {
        Self {
            running: HashSet::new(),
            waiting: HashMap::new(),
        }
    }
}

impl<J> WriteQueue<J> {
    fn start_or_wait(&mut self, key: &SharedString, job: J) -> Option<J> {
        if self.running.contains(key) {
            self.waiting.entry(key.clone()).or_default().push_back(job);
            None
        } else {
            self.running.insert(key.clone());
            Some(job)
        }
    }

    fn finish_and_take_next(&mut self, key: &SharedString) -> Option<J> {
        let next = self.waiting.get_mut(key).and_then(VecDeque::pop_front);
        if self.waiting.get(key).is_some_and(VecDeque::is_empty) {
            self.waiting.remove(key);
        }
        if next.is_none() {
            self.running.remove(key);
        }
        next
    }

    fn is_busy(&self, key: &str) -> bool {
        self.running.contains(key)
    }

    fn is_idle(&self) -> bool {
        self.running.is_empty() && self.waiting.is_empty()
    }
}

struct GlobalSettingsStore(Entity<SettingsStore>);

impl Global for GlobalSettingsStore {}

fn default_device() -> AudioDevice {
    AudioDevice {
        index: "default".into(),
        name: "Default".into(),
        is_default: true,
    }
}

fn with_default_device(devices: Vec<AudioDevice>) -> Vec<AudioDevice> {
    std::iter::once(default_device())
        .chain(
            devices
                .into_iter()
                .filter(|d| !d.name.eq_ignore_ascii_case("default")),
        )
        .collect()
}

impl SettingsStore {
    pub fn init(cx: &mut App) {
        let store = cx.new(Self::new);
        cx.set_global(GlobalSettingsStore(store));
    }

    pub fn global(cx: &App) -> Entity<Self> {
        cx.global::<GlobalSettingsStore>().0.clone()
    }

    pub fn get(cx: &App) -> &AppSettings {
        &cx.global::<GlobalSettingsStore>().0.read(cx).settings
    }

    fn new(cx: &mut Context<Self>) -> Self {
        let app = AppHandle::global().clone();
        cx.subscribe(
            &event_bus(cx),
            |this, _, event: &AppEvent, cx| match event.name.as_str() {
                "model-state-changed" => this.reload_unless_writing(cx),
                "settings-changed" => this.reload_unless_writing(cx),
                _ => {}
            },
        )
        .detach();

        Self {
            settings: settings::get_settings(&app),
            defaults: settings::get_default_settings(),
            fetching: HashSet::new(),
            writes: WriteQueue::default(),
            audio_devices: Vec::new(),
            output_devices: Vec::new(),
            custom_sounds: crate::commands::audio::check_custom_sounds(app.clone()),
            post_process_models: HashMap::new(),
            app,
        }
    }

    pub fn app(&self) -> &AppHandle {
        &self.app
    }

    pub fn reload_unless_writing(&mut self, cx: &mut Context<Self>) {
        if self.writes.is_idle() {
            self.settings = settings::get_settings(&self.app);
        }
        cx.notify();
    }

    pub fn is_updating(&self, key: &str) -> bool {
        self.fetching.contains(key) || self.writes.is_busy(key)
    }

    pub fn update(
        &mut self,
        key: &str,
        apply: impl FnOnce(&mut AppSettings),
        command: impl FnOnce(AppHandle) -> Result<(), String> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let app = self.app.clone();
        self.update_async(key, apply, async move { command(app) }, cx);
    }

    pub fn update_async(
        &mut self,
        key: &str,
        apply: impl FnOnce(&mut AppSettings),
        command: impl Future<Output = Result<(), String>> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        self.write(key, apply, command, None, cx);
    }

    pub fn update_async_then(
        &mut self,
        key: &str,
        apply: impl FnOnce(&mut AppSettings),
        command: impl Future<Output = Result<(), String>> + Send + 'static,
        on_done: impl FnOnce(Result<(), String>, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) {
        self.write(key, apply, command, Some(Box::new(on_done)), cx);
    }

    fn write(
        &mut self,
        key: &str,
        apply: impl FnOnce(&mut AppSettings),
        command: impl Future<Output = Result<(), String>> + Send + 'static,
        on_done: Option<OnDone>,
        cx: &mut Context<Self>,
    ) {
        let key = SharedString::from(key.to_string());
        apply(&mut self.settings);
        let write = Write {
            job: Box::pin(command),
            on_done,
        };
        if let Some(write) = self.writes.start_or_wait(&key, write) {
            self.start_write(key, write, cx);
        }
        cx.notify();
    }

    fn start_write(&mut self, key: SharedString, write: Write, cx: &mut Context<Self>) {
        let Write { job, on_done } = write;
        cx.spawn(async move |this, cx| {
            let result = crate::runtime::run(job).await;
            if let Err(e) = &result {
                log::error!("Failed to update setting {}: {}", key, e);
            }
            let _ = this.update(cx, |this, cx| {
                if let Some(next) = this.writes.finish_and_take_next(&key) {
                    this.start_write(key, next, cx);
                }
                this.reload_unless_writing(cx);
            });
            // Outside the store's update, so `on_done` can update the store itself.
            if let Some(on_done) = on_done {
                let _ = cx.update(|cx| on_done(result, cx));
            }
        })
        .detach();
    }

    pub fn refresh_audio_devices(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let devices = crate::runtime::run(crate::commands::audio::get_available_microphones())
                .await
                .unwrap_or_else(|e| {
                    log::error!("Failed to load audio devices: {}", e);
                    Vec::new()
                });
            let _ = this.update(cx, |this, cx| {
                let devices = with_default_device(devices);
                if this.audio_devices != devices {
                    this.audio_devices = devices;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn refresh_output_devices(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let devices =
                crate::runtime::run(crate::commands::audio::get_available_output_devices())
                    .await
                    .unwrap_or_else(|e| {
                        log::error!("Failed to load output devices: {}", e);
                        Vec::new()
                    });
            let _ = this.update(cx, |this, cx| {
                this.output_devices = with_default_device(devices);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn update_binding(
        &mut self,
        id: String,
        binding: String,
        on_done: impl FnOnce(Result<(), String>, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) {
        let key = format!("binding_{id}");
        let app = self.app.clone();
        let (shown_id, shown) = (id.clone(), binding.clone());
        self.update_async_then(
            &key,
            move |settings| {
                if let Some(entry) = settings.bindings.get_mut(&shown_id) {
                    entry.current_binding = shown;
                }
            },
            async move {
                binding_outcome(
                    crate::runtime::spawn_blocking(move || {
                        crate::shortcut::change_binding(app, id, binding)
                    })
                    .await,
                )
            },
            on_done,
            cx,
        );
    }

    /// Adds `binding` to binding `id`'s shortcuts, or with `previous`, puts it in place of that
    /// extra shortcut.
    pub fn set_extra_binding(
        &mut self,
        id: String,
        previous: Option<String>,
        binding: String,
        on_done: impl FnOnce(Result<(), String>, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) {
        let key = format!("binding_{id}");
        let app = self.app.clone();
        let (shown_id, shown_previous, shown) = (id.clone(), previous.clone(), binding.clone());
        self.update_async_then(
            &key,
            move |settings| {
                let Some(entry) = settings.bindings.get_mut(&shown_id) else {
                    return;
                };
                match shown_previous.and_then(|p| entry.extra_bindings.iter().position(|k| *k == p))
                {
                    Some(position) => entry.extra_bindings[position] = shown,
                    None => entry.extra_bindings.push(shown),
                }
            },
            async move {
                binding_outcome(
                    crate::runtime::spawn_blocking(move || {
                        crate::shortcut::set_extra_binding(app, id, previous, binding)
                    })
                    .await,
                )
            },
            on_done,
            cx,
        );
    }

    /// Removes shortcut `binding` from binding `id`. Removing the first moves the next one up.
    pub fn remove_shortcut(
        &mut self,
        id: String,
        binding: String,
        on_done: impl FnOnce(Result<(), String>, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) {
        let key = format!("binding_{id}");
        let app = self.app.clone();
        let (shown_id, shown) = (id.clone(), binding.clone());
        self.update_async_then(
            &key,
            move |settings| {
                if let Some(entry) = settings.bindings.get_mut(&shown_id)
                    && let Some(updated) = entry.without(&shown)
                {
                    *entry = updated;
                }
            },
            async move {
                binding_outcome(
                    crate::runtime::spawn_blocking(move || {
                        crate::shortcut::remove_shortcut(app, id, binding)
                    })
                    .await,
                )
            },
            on_done,
            cx,
        );
    }

    pub fn reset_binding(&mut self, id: String, cx: &mut Context<Self>) {
        let key = format!("binding_{id}");
        let app = self.app.clone();
        self.update_async(
            &key,
            |_| {},
            async move {
                binding_outcome(
                    crate::runtime::spawn_blocking(move || crate::shortcut::reset_binding(app, id))
                        .await,
                )
            },
            cx,
        );
    }

    pub fn fetch_post_process_models(&mut self, provider_id: String, cx: &mut Context<Self>) {
        let key = format!("post_process_models_fetch:{provider_id}");
        self.fetching.insert(key.clone().into());
        cx.notify();
        let app = self.app.clone();
        cx.spawn(async move |this, cx| {
            let id = provider_id.clone();
            let result =
                crate::runtime::run(crate::shortcut::fetch_post_process_models(app, id)).await;
            let _ = this.update(cx, |this, cx| {
                this.fetching.remove(key.as_str());
                match result {
                    Ok(models) => {
                        this.post_process_models.insert(provider_id, models);
                    }
                    Err(e) => log::error!("Failed to fetch models: {}", e),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

fn binding_outcome(
    result: Result<Result<BindingResponse, String>, tokio::task::JoinError>,
) -> Result<(), String> {
    let response = result.map_err(|e| e.to_string())??;
    if response.success {
        Ok(())
    } else {
        Err(response.error.unwrap_or_else(|| {
            crate::i18n::t("settings.general.shortcut.errors.updateBinding").to_string()
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::WriteQueue;
    use gpui::SharedString;

    fn key(name: &'static str) -> SharedString {
        SharedString::from(name)
    }

    #[test]
    fn the_first_write_for_a_setting_starts_at_once() {
        let mut queue = WriteQueue::<u32>::default();
        let k = key("volume");
        assert_eq!(queue.start_or_wait(&k, 1), Some(1));
        assert!(!queue.is_idle());
    }

    #[test]
    fn waiting_writes_run_in_the_order_they_arrived() {
        let mut queue = WriteQueue::<u32>::default();
        let k = key("volume");
        assert_eq!(queue.start_or_wait(&k, 1), Some(1));
        assert_eq!(queue.start_or_wait(&k, 2), None);
        assert_eq!(queue.start_or_wait(&k, 3), None);
        assert_eq!(queue.finish_and_take_next(&k), Some(2));
        assert_eq!(queue.finish_and_take_next(&k), Some(3));
        assert_eq!(queue.finish_and_take_next(&k), None);
        assert!(queue.is_idle());
    }

    #[test]
    fn the_queue_is_busy_while_a_write_waits() {
        let mut queue = WriteQueue::<u32>::default();
        let k = key("volume");
        assert_eq!(queue.start_or_wait(&k, 1), Some(1));
        assert_eq!(queue.start_or_wait(&k, 2), None);
        assert_eq!(queue.finish_and_take_next(&k), Some(2));
        assert!(!queue.is_idle());
        assert_eq!(queue.finish_and_take_next(&k), None);
        assert!(queue.is_idle());
    }

    #[test]
    fn the_queue_is_busy_until_the_last_write_ends() {
        let mut queue = WriteQueue::<u32>::default();
        let (a, b) = (key("a"), key("b"));
        assert_eq!(queue.start_or_wait(&a, 1), Some(1));
        assert_eq!(queue.start_or_wait(&b, 2), Some(2));
        assert_eq!(queue.finish_and_take_next(&a), None);
        assert!(!queue.is_idle());
        assert_eq!(queue.finish_and_take_next(&b), None);
        assert!(queue.is_idle());
    }
}
