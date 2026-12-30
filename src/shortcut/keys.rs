mod error;
mod listener;
mod manager;
mod platform;
mod types;

pub use listener::KeyboardListener;
#[cfg(test)]
pub use listener::SyntheticKeys;
pub use manager::HotkeyManager;
pub(crate) use platform::macos::keycode::keycode_to_key;
#[cfg(test)]
pub use types::KeyEvent;
pub use types::{Hotkey, HotkeyId, HotkeyState, Key, Modifiers};
