use super::hub::{Ending, Phase};
use super::{HUB, view};
use crate::app_handle::AppHandle;
use crate::settings::get_settings;
use crate::shortcut;

pub const START: &str = "collaborate_start";
pub const MUTE: &str = "collaborate_mute";
pub const END: &str = "collaborate_end";

const ALL: [&str; 3] = [START, MUTE, END];

pub fn is_ours(id: &str) -> bool {
    ALL.contains(&id)
}

fn is_useful_in(phase: Phase, id: &str) -> bool {
    match id {
        START => phase == Phase::Invited,
        MUTE | END => phase == Phase::Live,
        _ => true,
    }
}

/// Whether shortcut `id` would do something if the user pressed it now. Collaborate's shortcuts
/// register only while they would, so other apps get those keys the rest of the time.
pub fn is_useful_now(id: &str) -> bool {
    !is_ours(id) || is_useful_in(HUB.lock().phase, id)
}

/// Registers and unregisters the shortcuts as sessions come and go, for as long as Bespoke runs.
pub fn follow_sessions(app: &AppHandle) {
    let app = app.clone();
    crate::runtime::spawn(async move {
        let mut revision = HUB.revision.subscribe();
        let mut registered_for = Phase::Idle;
        loop {
            let phase = HUB.lock().phase;
            if phase != registered_for {
                let app = app.clone();
                let registering =
                    crate::runtime::spawn_blocking(move || change(&app, registered_for, phase));
                if let Err(error) = registering.await {
                    log::error!("Couldn't register Collaborate's shortcuts: {error}");
                }
                registered_for = phase;
            }
            if revision.changed().await.is_err() {
                return;
            }
        }
    });
}

fn change(app: &AppHandle, from: Phase, to: Phase) {
    let bindings = get_settings(app).bindings;
    for id in ALL {
        let Some(binding) = bindings.get(id) else {
            continue;
        };
        match (is_useful_in(from, id), is_useful_in(to, id)) {
            (false, true) => shortcut::register_all(app, binding),
            (true, false) => shortcut::unregister_all(app, binding),
            _ => {}
        }
    }
    crate::secure_input::reconcile_fallback(app);
}

pub fn press(app: &AppHandle, id: &str) {
    match id {
        START => app.with_ui(view::accept_invitation),
        MUTE => HUB.toggle_mute(),
        END if super::is_running() => super::end(Ending::User),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_shortcut_registers_only_while_it_does_something() {
        let useful = |phase| ALL.map(|id| is_useful_in(phase, id));
        assert_eq!(useful(Phase::Idle), [false, false, false]);
        assert_eq!(useful(Phase::Invited), [true, false, false]);
        assert_eq!(useful(Phase::Live), [false, true, true]);
        assert!(is_useful_now("annotate"));
    }
}
