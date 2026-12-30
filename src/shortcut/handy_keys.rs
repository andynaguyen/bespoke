use super::keys::{Hotkey, HotkeyId, HotkeyManager, HotkeyState, Key, KeyboardListener, Modifiers};
use crate::app_handle::AppHandle;
use log::{debug, error, info};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, Weak};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::settings::{self, ShortcutBinding, get_settings};

use super::handler::handle_shortcut_event;

const MANAGER_REPLY_TIMEOUT: Duration = Duration::from_secs(2);

enum RequestError {
    Failed(String),
    StillQueued,
    ManagerStopped,
}

impl std::fmt::Display for RequestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Failed(reason) => f.write_str(reason),
            Self::StillQueued => f.write_str("Shortcut manager did not answer in time"),
            Self::ManagerStopped => f.write_str("Shortcut manager is not running"),
        }
    }
}

type Reply = Result<(), String>;

enum ManagerCommand {
    Register {
        binding_id: String,
        hotkey_string: String,
        response: Sender<Reply>,
    },
    Unregister {
        binding_id: String,
        response: Sender<Reply>,
    },
    /// Hotkey events are waiting in the manager. This only wakes the thread that takes them.
    HotkeyEventsReady,
    Shutdown,
}

struct ManagerQueue {
    commands: Arc<Sender<ManagerCommand>>,
    overdue_reply: Mutex<Option<Receiver<Reply>>>,
}

impl ManagerQueue {
    fn new(commands: Sender<ManagerCommand>) -> Self {
        Self {
            commands: Arc::new(commands),
            overdue_reply: Mutex::new(None),
        }
    }

    /// Wakes the manager thread to take hotkey events. It holds the queue weakly, so the thread
    /// still ends when the queue drops.
    fn waker(&self) -> impl Fn() + Send + 'static {
        let commands: Weak<Sender<ManagerCommand>> = Arc::downgrade(&self.commands);
        move || {
            if let Some(commands) = commands.upgrade() {
                let _ = commands.send(ManagerCommand::HotkeyEventsReady);
            }
        }
    }

    /// Queues a command and waits up to `patience` for the manager's reply. While the manager
    /// owes a reply from an earlier timeout, the command is queued without a wait, so a stuck
    /// manager costs its callers one `patience` however many commands they send.
    fn request(
        &self,
        patience: Duration,
        command: impl FnOnce(Sender<Reply>) -> ManagerCommand,
    ) -> Result<(), RequestError> {
        let (tx, rx) = mpsc::channel();
        self.commands
            .send(command(tx))
            .map_err(|_| RequestError::ManagerStopped)?;

        if self.manager_owes_a_reply() {
            return Err(RequestError::StillQueued);
        }
        match rx.recv_timeout(patience) {
            Ok(reply) => reply.map_err(RequestError::Failed),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Ok(mut overdue) = self.overdue_reply.lock() {
                    *overdue = Some(rx);
                }
                Err(RequestError::StillQueued)
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(RequestError::ManagerStopped),
        }
    }

    fn manager_owes_a_reply(&self) -> bool {
        let Ok(mut overdue) = self.overdue_reply.lock() else {
            return false;
        };
        let owes = overdue
            .as_ref()
            .is_some_and(|reply| matches!(reply.try_recv(), Err(mpsc::TryRecvError::Empty)));
        if !owes {
            *overdue = None;
        }
        owes
    }
}

pub struct HandyKeysState {
    manager: ManagerQueue,
    thread_handle: Mutex<Option<JoinHandle<()>>>,
    recording_listener: Mutex<Option<KeyboardListener>>,
    recording_running: Arc<AtomicBool>,
}

#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub struct FrontendKeyEvent {
    pub modifiers: Vec<String>,
    pub key: Option<String>,
    pub is_key_down: bool,
    pub hotkey_string: String,
}

impl HandyKeysState {
    pub fn new(app: AppHandle) -> Result<Self, String> {
        Self::start(
            |wake| HotkeyManager::new_with_blocking(wake).map_err(|e| e.to_string()),
            move |binding_id, is_pressed| handle_shortcut_event(&app, binding_id, is_pressed),
        )
    }

    /// Runs the manager that `create` makes on its own thread, which calls `on_shortcut` with
    /// each binding pressed or released.
    fn start(
        create: impl FnOnce(Box<dyn Fn() + Send>) -> Result<HotkeyManager, String> + Send + 'static,
        on_shortcut: impl Fn(&str, bool) + Send + 'static,
    ) -> Result<Self, String> {
        let (cmd_tx, cmd_rx) = mpsc::channel::<ManagerCommand>();
        let (ready_tx, ready_rx) = mpsc::channel();

        let manager = ManagerQueue::new(cmd_tx);
        let wake = Box::new(manager.waker());
        let thread_handle = thread::spawn(move || {
            Self::manager_thread(cmd_rx, move || create(wake), on_shortcut, ready_tx);
        });

        ready_rx
            .recv()
            .map_err(|_| "Shortcut manager stopped during initialization".to_string())??;

        Ok(Self {
            manager,
            thread_handle: Mutex::new(Some(thread_handle)),
            recording_listener: Mutex::new(None),
            recording_running: Arc::new(AtomicBool::new(false)),
        })
    }

    fn manager_thread(
        cmd_rx: Receiver<ManagerCommand>,
        create: impl FnOnce() -> Result<HotkeyManager, String>,
        on_shortcut: impl Fn(&str, bool),
        ready: Sender<Result<(), String>>,
    ) {
        info!("handy-keys manager thread started");

        let manager = match create() {
            Ok(m) => m,
            Err(e) => {
                error!("Failed to create HotkeyManager: {}", e);
                let _ = ready.send(Err(format!("Failed to create shortcut listener: {}", e)));
                return;
            }
        };
        let _ = ready.send(Ok(()));

        let mut binding_to_hotkey: HashMap<String, HotkeyId> = HashMap::new();
        let mut hotkey_to_binding: HashMap<HotkeyId, (String, String)> = HashMap::new();

        // Take every waiting hotkey event before each command. A release must reach its binding
        // before an unregister queued ahead of it removes the binding.
        loop {
            while let Some(event) = manager.try_recv() {
                if let Some((binding_id, hotkey_string)) = hotkey_to_binding.get(&event.id) {
                    debug!(
                        "handy-keys event: binding={}, hotkey={}, state={:?}",
                        binding_id, hotkey_string, event.state
                    );
                    let is_pressed = event.state == HotkeyState::Pressed;
                    on_shortcut(binding_id, is_pressed);
                }
            }

            match cmd_rx.recv() {
                Ok(cmd) => match cmd {
                    ManagerCommand::Register {
                        binding_id,
                        hotkey_string,
                        response,
                    } => {
                        let result = Self::do_replace_registration(
                            &manager,
                            &mut binding_to_hotkey,
                            &mut hotkey_to_binding,
                            &binding_id,
                            &hotkey_string,
                        );
                        let _ = response.send(result);
                    }
                    ManagerCommand::Unregister {
                        binding_id,
                        response,
                    } => {
                        let result = Self::do_unregister(
                            &manager,
                            &mut binding_to_hotkey,
                            &mut hotkey_to_binding,
                            &binding_id,
                        );
                        let _ = response.send(result);
                    }
                    ManagerCommand::HotkeyEventsReady => {}
                    ManagerCommand::Shutdown => {
                        info!("handy-keys manager thread shutting down");
                        break;
                    }
                },
                Err(mpsc::RecvError) => {
                    info!("Command channel disconnected, shutting down");
                    break;
                }
            }
        }

        info!("handy-keys manager thread stopped");
    }

    fn do_replace_registration(
        manager: &HotkeyManager,
        binding_to_hotkey: &mut HashMap<String, HotkeyId>,
        hotkey_to_binding: &mut HashMap<HotkeyId, (String, String)>,
        binding_id: &str,
        hotkey_string: &str,
    ) -> Result<(), String> {
        let hotkey: Hotkey = hotkey_string
            .parse()
            .map_err(|e| format!("Failed to parse hotkey '{}': {}", hotkey_string, e))?;

        Self::do_unregister(manager, binding_to_hotkey, hotkey_to_binding, binding_id)?;

        let id = manager
            .register(hotkey)
            .map_err(|e| format!("Failed to register hotkey: {}", e))?;

        binding_to_hotkey.insert(binding_id.to_string(), id);
        hotkey_to_binding.insert(id, (binding_id.to_string(), hotkey_string.to_string()));

        debug!(
            "Registered handy-keys shortcut: {} -> {:?}",
            binding_id, hotkey
        );
        Ok(())
    }

    fn do_unregister(
        manager: &HotkeyManager,
        binding_to_hotkey: &mut HashMap<String, HotkeyId>,
        hotkey_to_binding: &mut HashMap<HotkeyId, (String, String)>,
        binding_id: &str,
    ) -> Result<(), String> {
        if let Some(id) = binding_to_hotkey.remove(binding_id) {
            manager
                .unregister(id)
                .map_err(|e| format!("Failed to unregister hotkey: {}", e))?;
            hotkey_to_binding.remove(&id);
            debug!("Unregistered handy-keys shortcut: {}", binding_id);
        }
        Ok(())
    }

    pub fn register(&self, binding: &ShortcutBinding) -> Result<(), String> {
        self.manager
            .request(MANAGER_REPLY_TIMEOUT, |response| ManagerCommand::Register {
                binding_id: binding.id.clone(),
                hotkey_string: binding.current_binding.clone(),
                response,
            })
            .map_err(|e| e.to_string())
    }

    pub fn unregister(&self, binding: &ShortcutBinding) -> Result<(), String> {
        self.manager
            .request(MANAGER_REPLY_TIMEOUT, |response| {
                ManagerCommand::Unregister {
                    binding_id: binding.id.clone(),
                    response,
                }
            })
            .map_err(|e| e.to_string())
    }

    pub fn start_recording(&self, app: &AppHandle) -> Result<(), String> {
        if self.recording_running.load(Ordering::SeqCst) {
            return Err("Already recording".into());
        }

        let listener = KeyboardListener::new()
            .map_err(|e| format!("Failed to create keyboard listener: {}", e))?;

        {
            let mut recording = self
                .recording_listener
                .lock()
                .map_err(|_| "Failed to lock recording_listener")?;
            *recording = Some(listener);
        }

        self.recording_running.store(true, Ordering::SeqCst);

        let app_clone = app.clone();
        let recording_running = Arc::clone(&self.recording_running);
        thread::spawn(move || {
            Self::recording_loop(app_clone, recording_running);
        });

        debug!("Started handy-keys recording mode");
        Ok(())
    }

    fn recording_loop(app: AppHandle, running: Arc<AtomicBool>) {
        while running.load(Ordering::SeqCst) {
            let event = {
                let state = match app.try_state::<HandyKeysState>() {
                    Some(s) => s,
                    None => break,
                };
                let listener = state.recording_listener.lock().ok();
                listener.as_ref().and_then(|l| l.as_ref()?.try_recv())
            };

            if let Some(key_event) = event {
                let modifiers = modifiers_to_strings(key_event.modifiers);
                let key = key_event.key.map(|k| k.to_string().to_lowercase());
                // Tauri's keyboard parser cannot read side-specific modifiers.
                // Its macOS recorder still uses native events for extra mouse buttons.
                let hotkey_string = if get_settings(&app).keyboard_implementation
                    == settings::KeyboardImplementation::Tauri
                {
                    modifiers
                        .iter()
                        .chain(key.iter())
                        .cloned()
                        .collect::<Vec<_>>()
                        .join("+")
                } else {
                    key_event
                        .as_hotkey()
                        .map(|h| h.to_handy_string())
                        .unwrap_or_default()
                };
                let frontend_event = FrontendKeyEvent {
                    modifiers,
                    key,
                    is_key_down: key_event.is_key_down,
                    hotkey_string,
                };

                if let Err(e) = app.emit("handy-keys-event", &frontend_event) {
                    error!("Failed to emit key event: {}", e);
                }
            } else {
                thread::sleep(std::time::Duration::from_millis(10));
            }
        }

        debug!("Recording loop ended");
    }

    pub fn stop_recording(&self) -> Result<(), String> {
        self.recording_running.store(false, Ordering::SeqCst);

        let listener = self
            .recording_listener
            .lock()
            .map_err(|_| "Failed to lock recording_listener")?
            .take();
        if let Some(listener) = listener {
            join_in_background(listener);
        }

        debug!("Stopped handy-keys recording mode");
        Ok(())
    }
}

impl Drop for HandyKeysState {
    fn drop(&mut self) {
        self.recording_running.store(false, Ordering::SeqCst);

        let _ = self.manager.commands.send(ManagerCommand::Shutdown);

        if let Ok(mut handle) = self.thread_handle.lock()
            && let Some(h) = handle.take()
        {
            let _ = h.join();
        }
    }
}

fn join_in_background(listener: KeyboardListener) {
    thread::spawn(move || drop(listener));
}

fn modifiers_to_strings(modifiers: Modifiers) -> Vec<String> {
    let mut result = Vec::new();

    if modifiers.intersects(Modifiers::CTRL) {
        result.push("ctrl".to_string());
    }
    if modifiers.intersects(Modifiers::OPT) {
        result.push("option".to_string());
    }
    if modifiers.intersects(Modifiers::SHIFT) {
        result.push("shift".to_string());
    }
    if modifiers.intersects(Modifiers::CMD) {
        result.push("command".to_string());
    }
    if modifiers.intersects(Modifiers::FN) {
        result.push("fn".to_string());
    }

    result
}

pub fn validate_shortcut(raw: &str) -> Result<(), String> {
    if raw.trim().is_empty() {
        return Err("Shortcut cannot be empty".into());
    }
    let hotkey = raw
        .parse::<Hotkey>()
        .map_err(|e| format!("Invalid shortcut for HandyKeys: {}", e))?;
    if matches!(hotkey.key, Some(Key::MouseLeft | Key::MouseRight)) && hotkey.modifiers.is_empty() {
        return Err("Left and right mouse buttons require a modifier key".into());
    }
    Ok(())
}

pub fn is_mouse_shortcut(raw: &str) -> bool {
    raw.parse::<Hotkey>()
        .ok()
        .and_then(|hotkey| hotkey.key)
        .is_some_and(Key::is_mouse_button)
}

fn ensure_initialized(app: &AppHandle) -> Result<(), String> {
    static INITIALIZATION: Mutex<()> = Mutex::new(());
    let _guard = INITIALIZATION
        .lock()
        .map_err(|_| "Failed to lock shortcut listener initialization")?;
    if app.try_state::<HandyKeysState>().is_none() {
        app.manage(HandyKeysState::new(app.clone())?);
    }
    Ok(())
}

pub fn init_shortcuts(app: &AppHandle) -> Result<(), String> {
    ensure_initialized(app)?;

    for (id, binding) in super::startup_bindings(app) {
        if let Err(e) = register_shortcut(app, binding) {
            error!(
                "Failed to register handy-keys shortcut {} during init: {}",
                id, e
            );
        }
    }

    info!("handy-keys shortcuts initialized");
    Ok(())
}

pub fn register_cancel_shortcut(app: &AppHandle) {
    let app_clone = app.clone();
    crate::runtime::spawn(async move {
        if let Some(cancel_binding) = get_settings(&app_clone).bindings.get("cancel").cloned()
            && let Some(state) = app_clone.try_state::<HandyKeysState>()
            && let Err(e) = state.register(&cancel_binding)
        {
            error!("Failed to register cancel shortcut: {}", e);
        }
    });
}

pub fn unregister_cancel_shortcut(app: &AppHandle) {
    let app_clone = app.clone();
    crate::runtime::spawn(async move {
        if let Some(cancel_binding) = get_settings(&app_clone).bindings.get("cancel").cloned()
            && let Some(state) = app_clone.try_state::<HandyKeysState>()
        {
            let _ = state.unregister(&cancel_binding);
        }
    });
}

pub fn register_shortcut(app: &AppHandle, binding: ShortcutBinding) -> Result<(), String> {
    validate_shortcut(&binding.current_binding)?;
    ensure_initialized(app)?;
    let state = app
        .try_state::<HandyKeysState>()
        .ok_or("HandyKeysState not initialized")?;
    state.register(&binding)
}

pub fn unregister_shortcut(app: &AppHandle, binding: ShortcutBinding) -> Result<(), String> {
    let state = app
        .try_state::<HandyKeysState>()
        .ok_or("HandyKeysState not initialized")?;
    state.unregister(&binding)
}

pub fn start_handy_keys_recording(app: AppHandle) -> Result<(), String> {
    // While Secure Input is active the tap receives no KeyDown/KeyUp, so the
    // recorder would silently capture just the modifier and overwrite the
    // binding with it (issue #1578). Refuse instead; the frontend maps this
    // marker to a localized explanation, and the noted impact makes the
    // warning banner appear with the full story.
    if crate::secure_input::is_enabled_now() {
        crate::secure_input::note_recorder_blocked(&app);
        return Err("secure-input-active".into());
    }

    ensure_initialized(&app)?;
    let state = app
        .try_state::<HandyKeysState>()
        .ok_or("HandyKeysState not initialized")?;

    super::suspend_all_shortcuts(&app);

    let result = state.start_recording(&app);
    if result.is_err() {
        super::resume_all_shortcuts(&app);
    }
    result
}

pub fn stop_handy_keys_recording(app: AppHandle) -> Result<(), String> {
    let state = app
        .try_state::<HandyKeysState>()
        .ok_or("HandyKeysState not initialized")?;

    let result = state.stop_recording();
    super::resume_all_shortcuts(&app);
    result
}

#[cfg(test)]
mod thread_tests;

#[cfg(test)]
mod tests {
    use super::{
        Hotkey, ManagerCommand, ManagerQueue, Reply, RequestError, is_mouse_shortcut,
        validate_shortcut,
    };
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::time::{Duration, Instant};

    const LONGER_THAN_THE_TEST: Duration = Duration::from_secs(30);

    fn unregister(queue: &ManagerQueue, patience: Duration) -> Result<(), RequestError> {
        queue.request(patience, |response| ManagerCommand::Unregister {
            binding_id: "transcribe".into(),
            response,
        })
    }

    fn next_reply_sender(commands: &Receiver<ManagerCommand>) -> Sender<Reply> {
        match commands.try_recv() {
            Ok(ManagerCommand::Unregister { response, .. }) => response,
            _ => panic!("expected a queued unregister"),
        }
    }

    #[test]
    fn a_stuck_manager_costs_one_timeout_for_any_number_of_commands() {
        let (commands, stuck_manager) = mpsc::channel();
        let queue = ManagerQueue::new(commands);

        let first = unregister(&queue, Duration::from_millis(20));
        assert!(matches!(first, Err(RequestError::StillQueued)));

        let started = Instant::now();
        for _ in 0..3 {
            let later = unregister(&queue, LONGER_THAN_THE_TEST);
            assert!(matches!(later, Err(RequestError::StillQueued)));
        }
        assert!(started.elapsed() < LONGER_THAN_THE_TEST / 2);

        assert_eq!(stuck_manager.try_iter().count(), 4);
    }

    #[test]
    fn callers_wait_again_once_the_manager_answers_the_overdue_command() {
        let (commands, manager) = mpsc::channel();
        let queue = ManagerQueue::new(commands);

        let overdue = unregister(&queue, Duration::from_millis(20));
        assert!(matches!(overdue, Err(RequestError::StillQueued)));
        next_reply_sender(&manager).send(Ok(())).unwrap();

        let answering = std::thread::spawn(move || {
            let reply = match manager.recv() {
                Ok(ManagerCommand::Unregister { response, .. }) => response,
                _ => panic!("expected a queued unregister"),
            };
            reply.send(Err("taken".to_string())).unwrap();
        });
        let waited_for = unregister(&queue, LONGER_THAN_THE_TEST);
        assert!(matches!(waited_for, Err(RequestError::Failed(reason)) if reason == "taken"));
        answering.join().unwrap();
    }

    #[test]
    fn extended_mouse_shortcuts_use_native_button_names() {
        for binding in ["mouse6", "mouse7", "mouse8", "ctrl+mouse8"] {
            assert!(is_mouse_shortcut(binding));
            assert!(validate_shortcut(binding).is_ok());
            let parsed: Hotkey = binding.parse().unwrap();
            assert_eq!(parsed.to_handy_string(), binding);
        }
    }

    #[test]
    fn accepts_supported_mouse_bindings() {
        for binding in [
            "MouseMiddle",
            "MouseX1",
            "MouseX2",
            "control+MouseLeft",
            "shift+MouseRight",
            "alt+MouseMiddle",
            "control+shift+MouseX1",
            "fn+MouseX2",
        ] {
            assert!(is_mouse_shortcut(binding), "{binding}");
            assert!(validate_shortcut(binding).is_ok(), "{binding}");
        }
    }

    #[test]
    fn rejects_unknown_buttons_and_multiple_main_inputs() {
        for binding in ["MouseX3", "control+MouseX1+Space", "MouseLeft+MouseRight"] {
            assert!(!is_mouse_shortcut(binding), "{binding}");
            assert!(validate_shortcut(binding).is_err(), "{binding}");
        }
    }
}
