//! Launch-at-login (autostart) handling.
//!
//! All platforms apply the setting through the `auto-launch` crate (the
//! library tauri-plugin-autostart wrapped, so existing entries match), except
//! macOS 13+ where the app registers itself as a login item via
//! `SMAppService`. The auto-launch launch agent plist carries no app
//! association, so the System Settings Login Items pane attributes it to the
//! code-signing certificate's developer name instead of the app (#337).
//! `SMAppService` login items are attributed to the app bundle itself and
//! appear under "Open at Login" with the app's name and icon.

use crate::app_handle::{APP_NAME, AppHandle};
use crate::settings::get_settings;

/// Applies the saved setting at launch, on its own thread, because `SMAppService` waits 70 to
/// 380 ms for a system daemon. Quitting doesn't wait for the thread. The next launch applies the
/// setting again.
pub fn apply_autostart_at_launch(app: AppHandle) {
    std::thread::spawn(move || apply_autostart(&app));
}

/// Applies the saved setting. Call it after saving a change, and never on the main thread.
pub fn apply_autostart(app: &AppHandle) {
    debug_assert!(
        objc2::MainThreadMarker::new().is_none(),
        "SMAppService blocks, so keep it off the main thread"
    );
    apply_saved(|| get_settings(app).autostart_enabled, set_autostart);
}

/// Reads the setting and applies it under one lock. Launch and a toggle can overlap, and whichever
/// runs last then applies the newest setting instead of one it read earlier.
fn apply_saved(saved: impl FnOnce() -> bool, apply: impl FnOnce(bool)) {
    static ONE_AT_A_TIME: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
    let _guard = ONE_AT_A_TIME.lock();
    apply(saved());
}

fn set_autostart(enabled: bool) {
    if macos::login_item_api_available() {
        macos::remove_plugin_launch_agent();
        macos::set_login_item(&macos::MainApp::new(), enabled);
        return;
    }

    let result = auto_launch().and_then(|manager| {
        if enabled {
            manager.enable()
        } else if manager.is_enabled()? {
            manager.disable()
        } else {
            Ok(())
        }
    });
    if let Err(e) = result {
        log::warn!(
            "Failed to apply autostart setting (enabled={}): {}",
            enabled,
            e
        );
    }
}

fn auto_launch() -> Result<auto_launch::AutoLaunch, auto_launch::Error> {
    let exe = std::env::current_exe()?;
    let exe = exe
        .ancestors()
        .find(|p| p.extension().is_some_and(|ext| ext == "app"))
        .map(std::path::Path::to_path_buf)
        .unwrap_or(exe);

    let mut builder = auto_launch::AutoLaunchBuilder::new();
    builder
        .set_app_name(APP_NAME)
        .set_app_path(&exe.to_string_lossy())
        .set_args(&[] as &[&str]);
    builder.set_use_launch_agent(true);
    builder.build()
}

mod macos {
    use std::path::{Path, PathBuf};

    use crate::app_handle::{APP_NAME, LEGACY_APP_NAME};
    use objc2::rc::Retained;
    use objc2::runtime::AnyClass;
    use objc2_foundation::NSError;
    use objc2_service_management::{SMAppService, SMAppServiceStatus};

    /// `SMAppService` requires macOS 13. The ServiceManagement framework is
    /// linked unconditionally (it has existed since 10.6), so looking up the
    /// class doubles as the OS version check: present exactly when the API is
    /// usable.
    pub fn login_item_api_available() -> bool {
        AnyClass::get(c"SMAppService").is_some()
    }

    /// The calls `set_login_item` makes, so tests can run it without touching this Mac's login
    /// items.
    pub trait LoginItem {
        fn status(&self) -> SMAppServiceStatus;
        fn register(&self) -> Result<(), Retained<NSError>>;
        fn unregister(&self) -> Result<(), Retained<NSError>>;
    }

    pub struct MainApp(Retained<SMAppService>);

    impl MainApp {
        pub fn new() -> Self {
            Self(unsafe { SMAppService::mainAppService() })
        }
    }

    impl LoginItem for MainApp {
        fn status(&self) -> SMAppServiceStatus {
            unsafe { self.0.status() }
        }

        fn register(&self) -> Result<(), Retained<NSError>> {
            unsafe { self.0.registerAndReturnError() }
        }

        fn unregister(&self) -> Result<(), Retained<NSError>> {
            unsafe { self.0.unregisterAndReturnError() }
        }
    }

    pub fn set_login_item(service: &impl LoginItem, enabled: bool) {
        let status = service.status();

        if enabled {
            if status == SMAppServiceStatus::Enabled {
                return;
            }
            match service.register() {
                Ok(()) => log::info!("Registered login item via SMAppService"),
                // Fails in dev (no signed app bundle) and when the user has
                // switched the item off in System Settings, which apps are
                // not allowed to override.
                Err(e) => log::warn!("Failed to register login item: {}", e),
            }
        } else {
            if status == SMAppServiceStatus::NotRegistered || status == SMAppServiceStatus::NotFound
            {
                return;
            }
            match service.unregister() {
                Ok(()) => log::info!("Unregistered login item via SMAppService"),
                Err(e) => log::warn!("Failed to unregister login item: {}", e),
            }
        }
    }

    pub fn remove_plugin_launch_agent() {
        let Some(home) = dirs::home_dir() else {
            return;
        };
        for name in [APP_NAME, LEGACY_APP_NAME] {
            remove_launch_agent_file(&plugin_launch_agent_path(&home, name));
        }
    }

    /// Path of the plist the auto-launch crate writes:
    /// `~/Library/LaunchAgents/{app name}.plist`.
    fn plugin_launch_agent_path(home: &Path, app_name: &str) -> PathBuf {
        home.join("Library")
            .join("LaunchAgents")
            .join(format!("{}.plist", app_name))
    }

    fn remove_launch_agent_file(path: &Path) {
        match std::fs::remove_file(path) {
            Ok(()) => log::info!("Removed legacy autostart launch agent {:?}", path),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => log::warn!("Failed to remove legacy launch agent {:?}: {}", path, e),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn sm_app_service_class_resolves() {
            assert!(login_item_api_available());
        }

        #[test]
        fn removes_existing_launch_agent() {
            let dir = tempfile::tempdir().unwrap();
            let plist = dir.path().join("Bespoke.plist");
            std::fs::write(&plist, "<plist/>").unwrap();

            remove_launch_agent_file(&plist);
            assert!(!plist.exists());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::thread::JoinHandle;
    use std::time::Duration;

    use objc2::rc::Retained;
    use objc2_foundation::NSError;
    use objc2_service_management::SMAppServiceStatus;
    use parking_lot::Mutex;

    use super::apply_saved;
    use super::macos::{LoginItem, set_login_item};

    const LONG: Duration = Duration::from_secs(10);

    /// A login item in memory. It records each call.
    struct Fake {
        status: Mutex<SMAppServiceStatus>,
        calls: Mutex<Vec<&'static str>>,
    }

    impl Fake {
        fn new(status: SMAppServiceStatus) -> Self {
            Self {
                status: Mutex::new(status),
                calls: Mutex::default(),
            }
        }
    }

    impl LoginItem for Fake {
        fn status(&self) -> SMAppServiceStatus {
            self.calls.lock().push("status");
            *self.status.lock()
        }

        fn register(&self) -> Result<(), Retained<NSError>> {
            self.calls.lock().push("register");
            *self.status.lock() = SMAppServiceStatus::Enabled;
            Ok(())
        }

        fn unregister(&self) -> Result<(), Retained<NSError>> {
            self.calls.lock().push("unregister");
            *self.status.lock() = SMAppServiceStatus::NotRegistered;
            Ok(())
        }
    }

    /// Stops the launch thread at one step until the test lets it go on.
    struct Pause {
        step: &'static str,
        reached: Sender<()>,
        go_on: Mutex<Receiver<()>>,
    }

    impl Pause {
        fn new(step: &'static str) -> (Self, Receiver<()>, Sender<()>) {
            let (reached, is_there) = channel();
            let (go_on, wait) = channel();
            let pause = Self {
                step,
                reached,
                go_on: Mutex::new(wait),
            };
            (pause, is_there, go_on)
        }

        fn at(&self, step: &str) {
            if step == self.step {
                self.reached.send(()).unwrap();
                self.go_on.lock().recv_timeout(LONG).unwrap();
            }
        }
    }

    /// The fake as the launch thread sees it, pausing around each call.
    struct Paused(Arc<Fake>, Arc<Pause>);

    impl LoginItem for Paused {
        fn status(&self) -> SMAppServiceStatus {
            let status = self.0.status();
            self.1.at("after status");
            status
        }

        fn register(&self) -> Result<(), Retained<NSError>> {
            let result = self.0.register();
            self.1.at("after change");
            result
        }

        fn unregister(&self) -> Result<(), Retained<NSError>> {
            let result = self.0.unregister();
            self.1.at("after change");
            result
        }
    }

    fn launch(saved: &Arc<AtomicBool>, item: &Arc<Fake>, pause: Pause) -> JoinHandle<()> {
        let (saved, pause) = (saved.clone(), Arc::new(pause));
        let item = Paused(item.clone(), pause.clone());
        std::thread::spawn(move || {
            pause.at("before lock");
            apply_saved(
                || {
                    let enabled = saved.load(SeqCst);
                    pause.at("after read");
                    enabled
                },
                |enabled| set_login_item(&item, enabled),
            );
        })
    }

    /// Saves the setting, then applies it, as `change_autostart_setting` does.
    fn toggle(saved: &Arc<AtomicBool>, item: &Arc<Fake>, enabled: bool) -> JoinHandle<()> {
        saved.store(enabled, SeqCst);
        let (saved, item) = (saved.clone(), item.clone());
        std::thread::spawn(move || {
            apply_saved(
                || saved.load(SeqCst),
                |enabled| set_login_item(&*item, enabled),
            );
        })
    }

    #[test]
    fn a_toggle_during_launch_wins_at_every_step() {
        let steps = ["before lock", "after read", "after status", "after change"];
        for step in steps {
            for new in [true, false] {
                // macOS already matches the new setting, so a launch that applies the older one
                // changes it.
                let wanted = if new {
                    SMAppServiceStatus::Enabled
                } else {
                    SMAppServiceStatus::NotRegistered
                };
                let saved = Arc::new(AtomicBool::new(!new));
                let item = Arc::new(Fake::new(wanted));
                let (pause, reached, go_on) = Pause::new(step);

                let launch = launch(&saved, &item, pause);
                reached.recv_timeout(LONG).unwrap();
                let toggle = toggle(&saved, &item, new);
                if step == "before lock" {
                    toggle.join().unwrap();
                    go_on.send(()).unwrap();
                } else {
                    // The toggle can't get in while the launch is at work.
                    std::thread::sleep(Duration::from_millis(20));
                    assert!(!toggle.is_finished(), "{step}");
                    go_on.send(()).unwrap();
                    toggle.join().unwrap();
                }
                launch.join().unwrap();
                assert_eq!(*item.status.lock(), wanted, "{step}, new setting {new}");
            }
        }
    }

    #[test]
    fn launch_reads_the_setting_only_once_it_has_the_lock() {
        let saved = Arc::new(AtomicBool::new(true));
        let item = Arc::new(Fake::new(SMAppServiceStatus::NotRegistered));
        let (pause, reading, go_on) = Pause::new("after read");
        go_on.send(()).unwrap();
        let mut waiting = None;
        apply_saved(
            || false,
            |_| {
                waiting = Some(launch(&saved, &item, pause));
                assert!(reading.recv_timeout(Duration::from_millis(100)).is_err());
                saved.store(false, SeqCst);
            },
        );
        waiting.unwrap().join().unwrap();
        assert_eq!(*item.calls.lock(), ["status"]);
    }

    #[test]
    fn makes_the_same_calls_for_each_status() {
        use SMAppServiceStatus as Status;
        let cases = [
            (true, Status::Enabled, None),
            (true, Status::NotRegistered, Some("register")),
            (true, Status::NotFound, Some("register")),
            (true, Status::RequiresApproval, Some("register")),
            (false, Status::NotRegistered, None),
            (false, Status::NotFound, None),
            (false, Status::Enabled, Some("unregister")),
            (false, Status::RequiresApproval, Some("unregister")),
        ];
        for (enabled, status, change) in cases {
            let item = Fake::new(status);
            set_login_item(&item, enabled);
            let expected: Vec<_> = std::iter::once("status").chain(change).collect();
            assert_eq!(*item.calls.lock(), expected, "{enabled} {status:?}");
        }
    }
}
