use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::io::ErrorKind;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use parking_lot::{Mutex, RwLock};
use serde::Serialize;

pub const APP_IDENTIFIER: &str = "com.andynguyen.bespoke";
pub const APP_NAME: &str = "Bespoke";

pub const LEGACY_IDENTIFIER: &str = "com.pais.handy";
pub const LEGACY_APP_NAME: &str = "Handy";

pub type Error = anyhow::Error;

pub enum UiMessage {
    Event(AppEvent),
    Call(Box<dyn FnOnce(&mut gpui::App) + Send>),
}

#[derive(Clone, Debug)]
pub struct AppEvent {
    pub name: String,
    pub payload: serde_json::Value,
}

impl AppEvent {
    pub fn parse<T: serde::de::DeserializeOwned>(&self) -> Option<T> {
        match serde_json::from_value(self.payload.clone()) {
            Ok(value) => Some(value),
            Err(e) => {
                log::warn!("Malformed payload for event '{}': {}", self.name, e);
                None
            }
        }
    }
}

type Listener = Arc<dyn Fn(&AppEvent) + Send + Sync>;

struct Inner {
    state: RwLock<HashMap<TypeId, Arc<dyn Any + Send + Sync>>>,
    listeners: Mutex<HashMap<String, Vec<Listener>>>,
    ui: async_channel::Sender<UiMessage>,
    stores: Mutex<HashMap<PathBuf, Arc<Store>>>,
}

#[derive(Clone)]
pub struct AppHandle {
    inner: Arc<Inner>,
}

static GLOBAL: OnceLock<AppHandle> = OnceLock::new();
static MAIN_THREAD: OnceLock<std::thread::ThreadId> = OnceLock::new();

pub fn is_main_thread() -> bool {
    MAIN_THREAD.get() == Some(&std::thread::current().id())
}

impl AppHandle {
    pub fn new() -> (Self, async_channel::Receiver<UiMessage>) {
        let (tx, rx) = async_channel::unbounded();
        let handle = Self {
            inner: Arc::new(Inner {
                state: RwLock::new(HashMap::new()),
                listeners: Mutex::new(HashMap::new()),
                ui: tx,
                stores: Mutex::new(HashMap::new()),
            }),
        };
        let _ = GLOBAL.set(handle.clone());
        let _ = MAIN_THREAD.set(std::thread::current().id());
        (handle, rx)
    }

    #[cfg(test)]
    pub fn detached() -> Self {
        let (tx, _rx) = async_channel::unbounded();
        Self {
            inner: Arc::new(Inner {
                state: RwLock::new(HashMap::new()),
                listeners: Mutex::new(HashMap::new()),
                ui: tx,
                stores: Mutex::new(HashMap::new()),
            }),
        }
    }

    pub fn global() -> &'static AppHandle {
        GLOBAL
            .get()
            .expect("AppHandle::new must run before AppHandle::global")
    }

    pub fn try_global() -> Option<&'static AppHandle> {
        GLOBAL.get()
    }

    pub fn manage<T: Send + Sync + 'static>(&self, value: T) -> bool {
        let mut state = self.inner.state.write();
        if state.contains_key(&TypeId::of::<T>()) {
            return false;
        }
        state.insert(TypeId::of::<T>(), Arc::new(value));
        true
    }

    pub fn state<T: Send + Sync + 'static>(&self) -> State<T> {
        self.try_state::<T>().unwrap_or_else(|| {
            panic!(
                "state() called before manage() for {}",
                std::any::type_name::<T>()
            )
        })
    }

    pub fn try_state<T: Send + Sync + 'static>(&self) -> Option<State<T>> {
        let value = self.inner.state.read().get(&TypeId::of::<T>())?.clone();
        value.downcast::<T>().ok().map(State)
    }

    pub fn emit<S: Serialize>(&self, event: &str, payload: S) -> Result<(), Error> {
        let event = AppEvent {
            name: event.to_string(),
            payload: serde_json::to_value(payload)?,
        };
        let listeners = self
            .inner
            .listeners
            .lock()
            .get(&event.name)
            .cloned()
            .unwrap_or_default();
        for listener in listeners {
            listener(&event);
        }
        self.inner
            .ui
            .try_send(UiMessage::Event(event))
            .map_err(|e| anyhow::anyhow!("UI channel closed: {e}"))
    }

    pub fn listen(&self, event: &str, handler: impl Fn(&AppEvent) + Send + Sync + 'static) {
        self.inner
            .listeners
            .lock()
            .entry(event.to_string())
            .or_default()
            .push(Arc::new(handler));
    }

    pub fn with_ui(&self, f: impl FnOnce(&mut gpui::App) + Send + 'static) {
        if self
            .inner
            .ui
            .try_send(UiMessage::Call(Box::new(f)))
            .is_err()
        {
            log::warn!("UI channel closed; dropping main-thread call");
        }
    }

    pub fn run_on_main_thread_sync<R: Send + 'static>(
        &self,
        f: impl FnOnce() -> R + Send + 'static,
    ) -> Result<R, Error> {
        if is_main_thread() {
            return Ok(f());
        }
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        self.with_ui(move |_| {
            let _ = tx.send(f());
        });
        rx.recv()
            .map_err(|_| anyhow::anyhow!("main thread dropped the call"))
    }

    pub fn restart(&self) {
        self.with_ui(|cx| cx.restart());
    }

    pub fn path(&self) -> PathResolver {
        PathResolver
    }

    pub fn clipboard(&self) -> crate::system_clipboard::Clipboard {
        crate::system_clipboard::Clipboard
    }

    pub fn store(&self, path: impl AsRef<Path>) -> Result<Arc<Store>, Error> {
        let path = path.as_ref();
        let path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.path().app_data_dir()?.join(path)
        };
        let mut stores = self.inner.stores.lock();
        if let Some(store) = stores.get(&path) {
            return Ok(store.clone());
        }
        let store = Arc::new(Store::load(path.clone()));
        stores.insert(path, store.clone());
        Ok(store)
    }
}

pub struct State<T>(Arc<T>);

impl<T> State<T> {
    pub fn inner(&self) -> &T {
        &self.0
    }
}

impl<T> Deref for State<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}

pub struct PathResolver;

impl PathResolver {
    pub fn app_data_dir(&self) -> Result<PathBuf, Error> {
        dirs::data_dir()
            .map(|dir| dir.join(APP_IDENTIFIER))
            .ok_or_else(|| anyhow::anyhow!("no data directory for this platform"))
    }

    pub fn app_log_dir(&self) -> Result<PathBuf, Error> {
        let dir = dirs::home_dir().map(|home| home.join("Library/Logs").join(APP_IDENTIFIER));
        dir.ok_or_else(|| anyhow::anyhow!("no log directory for this platform"))
    }

    pub fn resource_dir(&self) -> Result<PathBuf, Error> {
        Ok(resource_dir().to_path_buf())
    }

    pub fn resolve(&self, path: impl AsRef<Path>, base: BaseDirectory) -> Result<PathBuf, Error> {
        let base = match base {
            BaseDirectory::Resource => self.resource_dir()?,
            BaseDirectory::AppData => self.app_data_dir()?,
        };
        Ok(base.join(path))
    }
}

#[derive(Clone, Copy, Debug)]
pub enum BaseDirectory {
    Resource,
    AppData,
}

pub fn migrate_legacy_dirs() -> Vec<String> {
    let mut bases = vec![
        dirs::data_dir(),
        dirs::config_dir(),
        dirs::cache_dir(),
        dirs::data_local_dir(),
    ];
    bases.push(dirs::home_dir().map(|home| home.join("Library/Logs")));

    let mut notes = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for base in bases.into_iter().flatten() {
        if !seen.insert(base.clone()) {
            continue;
        }
        let legacy = base.join(LEGACY_IDENTIFIER);
        let current = base.join(APP_IDENTIFIER);
        if !legacy.is_dir() || current.exists() {
            continue;
        }
        notes.push(match std::fs::rename(&legacy, &current) {
            Ok(()) => format!("Moved {} to {}", legacy.display(), current.display()),
            Err(e) => format!("Failed to move {}: {e}", legacy.display()),
        });
    }
    notes
}

fn resource_dir() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf));
        let mut candidates = Vec::new();
        if let Some(exe_dir) = &exe_dir {
            candidates.push(exe_dir.join("../Resources"));
            candidates.push(exe_dir.to_path_buf());
            candidates.push(exe_dir.join("../lib/Bespoke"));
        }
        candidates.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")));
        candidates
            .into_iter()
            .find(|dir| dir.join("resources").is_dir())
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")))
    })
}

pub struct Store {
    path: PathBuf,
    contents: Mutex<StoreContents>,
}

struct StoreContents {
    values: serde_json::Map<String, serde_json::Value>,
    file: StoreFile,
}

#[derive(Clone, Copy, PartialEq)]
enum StoreFile {
    Missing,
    Loaded,
    /// Holds something this store lost, so the next write backs it up first.
    Damaged,
    Written,
}

impl Store {
    fn load(path: PathBuf) -> Self {
        let read = std::fs::read(&path);
        let missing = matches!(&read, Err(e) if e.kind() == ErrorKind::NotFound);
        let values =
            read.map_err(Error::from)
                .and_then(|bytes| match serde_json::from_slice(&bytes)? {
                    serde_json::Value::Object(map) => Ok(map),
                    _ => Err(anyhow::anyhow!("not a JSON object")),
                });
        let file = match &values {
            Ok(_) => StoreFile::Loaded,
            Err(_) if missing => StoreFile::Missing,
            Err(e) => {
                log::error!("Failed to load store {}: {}", path.display(), e);
                StoreFile::Damaged
            }
        };
        let values = values.unwrap_or_default();
        Self {
            path,
            contents: Mutex::new(StoreContents { values, file }),
        }
    }

    /// Whether there was no file to load.
    pub fn is_new(&self) -> bool {
        self.contents.lock().file == StoreFile::Missing
    }

    /// Makes the next write keep a backup of the file, for a caller that can't use a value in it.
    pub fn mark_damaged(&self) {
        let mut contents = self.contents.lock();
        if contents.file == StoreFile::Loaded {
            contents.file = StoreFile::Damaged;
        }
    }

    pub fn get(&self, key: &str) -> Option<serde_json::Value> {
        self.contents.lock().values.get(key).cloned()
    }

    pub fn set(&self, key: impl Into<String>, value: serde_json::Value) {
        let mut contents = self.contents.lock();
        contents.values.insert(key.into(), value);
        self.write(&mut contents);
    }

    fn write(&self, contents: &mut StoreContents) {
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let result = serde_json::to_vec_pretty(&contents.values)
            .map_err(anyhow::Error::from)
            .and_then(|bytes| {
                let tmp = self.path.with_extension("json.tmp");
                std::fs::write(&tmp, bytes)?;
                if contents.file == StoreFile::Damaged {
                    self.back_up()?;
                }
                contents.file = StoreFile::Written;
                std::fs::rename(&tmp, &self.path)?;
                Ok(())
            });
        if let Err(e) = result {
            log::error!("Failed to write store {}: {}", self.path.display(), e);
        }
    }

    /// Hard links the file under a backup name. The store's own path never goes missing, so a
    /// crash before the new file lands can't look like a first launch.
    fn back_up(&self) -> Result<(), Error> {
        let mut n = 1;
        loop {
            let backup = self.path.with_extension(format!("damaged-{n}.json"));
            match std::fs::hard_link(&self.path, &backup) {
                Ok(()) => {
                    log::warn!("Kept the damaged store as {}", backup.display());
                    return Ok(());
                }
                Err(e) if e.kind() == ErrorKind::AlreadyExists => n += 1,
                Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
                Err(e) => anyhow::bail!("no backup at {}: {e}", backup.display()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, Permissions};
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_damaged_store_is_backed_up_before_the_first_write() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings_store.json");
        let backup = |n: usize| dir.path().join(format!("settings_store.damaged-{n}.json"));

        let damaged = [r#"{"settings": 1,}"#, "null", ""];
        for (n, contents) in damaged.iter().enumerate() {
            fs::write(&path, contents).unwrap();
            fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();

            let store = Store::load(path.clone());
            assert_eq!(store.get("settings"), None);
            assert_eq!(fs::read_to_string(&path).unwrap(), *contents);

            store.set("settings", 2.into());
            store.set("settings", 3.into());
            assert_eq!(Store::load(path.clone()).get("settings"), Some(3.into()));
            assert!(backup(n + 1).exists(), "no backup of {contents:?}");
            let mode = fs::metadata(backup(n + 1)).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        for (n, contents) in damaged.iter().enumerate() {
            assert_eq!(fs::read_to_string(backup(n + 1)).unwrap(), *contents);
        }
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 4);
    }

    #[test]
    fn a_store_that_cannot_be_read_is_backed_up() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings_store.json");
        fs::write(&path, r#"{"settings": 1}"#).unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o000)).unwrap();

        Store::load(path.clone()).set("settings", 2.into());

        let backup = dir.path().join("settings_store.damaged-1.json");
        assert!(backup.exists(), "no backup");
        fs::set_permissions(&backup, Permissions::from_mode(0o600)).unwrap();
        assert_eq!(fs::read_to_string(backup).unwrap(), r#"{"settings": 1}"#);
    }

    #[test]
    fn a_failed_backup_leaves_the_store_alone_and_is_tried_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings_store.json");
        fs::write(&path, "damaged").unwrap();
        // The write can fill this file in a read-only folder, so the backup is what fails.
        fs::write(dir.path().join("settings_store.json.tmp"), "").unwrap();
        let store = Store::load(path.clone());

        fs::set_permissions(dir.path(), Permissions::from_mode(0o500)).unwrap();
        store.set("settings", 1.into());
        fs::set_permissions(dir.path(), Permissions::from_mode(0o700)).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "damaged");

        store.set("settings", 2.into());
        let backup = dir.path().join("settings_store.damaged-1.json");
        assert_eq!(fs::read_to_string(backup).ok().as_deref(), Some("damaged"));
    }

    #[test]
    fn a_crash_after_the_backup_leaves_the_damaged_store_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings_store.json");
        fs::write(&path, "damaged").unwrap();

        Store::load(path.clone()).back_up().unwrap();

        assert!(!Store::load(path).is_new());
        assert!(dir.path().join("settings_store.damaged-1.json").exists());
    }

    #[test]
    fn a_damaged_store_that_vanished_can_be_written() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings_store.json");
        fs::write(&path, "damaged").unwrap();
        let store = Store::load(path.clone());
        fs::remove_file(&path).unwrap();

        store.set("settings", 1.into());
        assert_eq!(Store::load(path).get("settings"), Some(1.into()));
    }

    #[test]
    fn a_store_this_process_wrote_is_never_backed_up() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings_store.json");
        fs::write(&path, r#"{"settings": "unusable"}"#).unwrap();
        let store = Store::load(path);
        store.mark_damaged();
        store.set("settings", 1.into());

        // Another thread parsed the old value before that write.
        store.mark_damaged();
        store.set("settings", 2.into());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn a_missing_store_is_empty_and_leaves_no_backup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings_store.json");
        Store::load(path.clone()).set("settings", 1.into());
        assert_eq!(Store::load(path).get("settings"), Some(1.into()));
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
