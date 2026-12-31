//! Drives the shortcut threads with synthetic key events in place of the event tap, which needs
//! an Accessibility grant that a test build doesn't have.

use super::HandyKeysState;
use crate::settings::ShortcutBinding;
use crate::shortcut::keys::{
    HotkeyManager, Key, KeyEvent, KeyboardListener, Modifiers, SyntheticKeys,
};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

const DEADLINE: Duration = Duration::from_secs(10);
const QUIET: Duration = Duration::from_millis(300);

struct Seen {
    binding: String,
    is_pressed: bool,
    at: Instant,
}

struct Rig {
    state: HandyKeysState,
    keys: SyntheticKeys,
    seen: Receiver<Seen>,
    /// One message for each key event that matched a hotkey, sent once the event is queued.
    matched: Receiver<()>,
}

fn start(wakes: bool, on_shortcut: impl Fn(&str, bool) + Send + 'static) -> Rig {
    let (listener, keys) = KeyboardListener::synthetic();
    let (seen_tx, seen) = mpsc::channel();
    let (matched_tx, matched) = mpsc::channel();
    let state = HandyKeysState::start(
        move |wake| {
            let wake = move || {
                if wakes {
                    wake();
                }
                let _ = matched_tx.send(());
            };
            Ok(HotkeyManager::with_listener(
                listener,
                Default::default(),
                wake,
            ))
        },
        move |binding, is_pressed| {
            let _ = seen_tx.send(Seen {
                binding: binding.to_string(),
                is_pressed,
                at: Instant::now(),
            });
            on_shortcut(binding, is_pressed);
        },
    )
    .unwrap();
    Rig {
        state,
        keys,
        seen,
        matched,
    }
}

impl Rig {
    fn next(&self) -> (String, bool) {
        let seen = self.seen.recv_timeout(DEADLINE).expect("a shortcut event");
        (seen.binding, seen.is_pressed)
    }

    fn stays_quiet(&self) -> bool {
        self.seen.recv_timeout(QUIET).is_err()
    }
}

fn binding(id: &str, keys: &str) -> ShortcutBinding {
    ShortcutBinding {
        id: id.to_string(),
        name: String::new(),
        description: String::new(),
        default_binding: String::new(),
        current_binding: keys.to_string(),
        extra_bindings: Vec::new(),
    }
}

fn ctrl(key: Key, is_key_down: bool) -> KeyEvent {
    KeyEvent {
        modifiers: Modifiers::CTRL_LEFT,
        key: Some(key),
        is_key_down,
    }
}

fn pressed(id: &str) -> (String, bool) {
    (id.to_string(), true)
}

fn released(id: &str) -> (String, bool) {
    (id.to_string(), false)
}

/// Runs `work` on another thread, so a hang fails the test instead of stopping the run.
fn finishes<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || tx.send(work()));
    rx.recv_timeout(DEADLINE).expect("the work hangs")
}

#[test]
fn dropping_an_idle_state_ends_every_thread() {
    let rig = start(true, |_, _| {});
    rig.state.register(&binding("a", "ctrl+k")).unwrap();
    std::thread::sleep(QUIET);

    let Rig {
        state, keys, seen, ..
    } = rig;
    finishes(move || drop(state));

    assert!(!keys.send(ctrl(Key::K, true)), "the tap's thread is alive");
    assert!(
        matches!(seen.try_recv(), Err(mpsc::TryRecvError::Disconnected)),
        "the manager's thread is alive"
    );
}

#[test]
fn dropping_a_state_with_events_queued_does_not_hang() {
    let rig = start(true, |_, _| std::thread::sleep(Duration::from_micros(100)));
    rig.state.register(&binding("a", "ctrl+k")).unwrap();
    for i in 0..2_000 {
        rig.keys.send(ctrl(Key::K, i % 2 == 0));
    }
    let state = rig.state;
    finishes(move || drop(state));
}

#[test]
fn commands_change_which_shortcuts_fire() {
    let rig = start(true, |_, _| {});
    let (main, extra) = (binding("a", "ctrl+k"), binding("a.extra.1", "ctrl+j"));
    rig.state.register(&main).unwrap();
    rig.state.register(&extra).unwrap();
    assert!(rig.state.register(&binding("b", "ctrl+k")).is_err());

    for (key, id) in [(Key::K, "a"), (Key::J, "a.extra.1")] {
        rig.keys.send(ctrl(key, true));
        assert_eq!(rig.next(), pressed(id));
        rig.keys.send(ctrl(key, false));
        assert_eq!(rig.next(), released(id));
    }

    rig.state.unregister(&main).unwrap();
    rig.keys.send(ctrl(Key::K, true));
    rig.keys.send(ctrl(Key::K, false));
    assert!(rig.stays_quiet());

    rig.state.register(&binding("a", "ctrl+l")).unwrap();
    rig.keys.send(ctrl(Key::L, true));
    assert_eq!(rig.next(), pressed("a"));
}

#[test]
fn a_release_queued_behind_an_unregister_still_reaches_its_binding() {
    let (open_gate, gate) = mpsc::channel::<()>();
    let rig = start(true, move |_, is_pressed| {
        if is_pressed {
            let _ = gate.recv_timeout(DEADLINE);
        }
    });
    let held = binding("a", "ctrl+k");
    rig.state.register(&held).unwrap();

    rig.keys.send(ctrl(Key::K, true));
    assert_eq!(rig.next(), pressed("a"));
    rig.matched.recv_timeout(DEADLINE).unwrap();

    // The handler is stuck, so this queues the command and gives up after the reply timeout.
    let asked = Instant::now();
    assert!(rig.state.unregister(&held).is_err());
    assert!(asked.elapsed() < super::MANAGER_REPLY_TIMEOUT + Duration::from_secs(1));

    rig.keys.send(ctrl(Key::K, false));
    rig.matched.recv_timeout(DEADLINE).unwrap();
    drop(open_gate);
    assert_eq!(rig.next(), released("a"));

    // Until the late reply to the unregister lands, `register` queues without waiting.
    let asked = Instant::now();
    while rig.state.manager.manager_owes_a_reply() {
        assert!(asked.elapsed() < DEADLINE, "no reply to the unregister");
        std::thread::sleep(Duration::from_millis(1));
    }
    rig.state.register(&binding("b", "ctrl+k")).unwrap();
    rig.keys.send(ctrl(Key::K, true));
    assert_eq!(rig.next(), pressed("b"));
}

#[test]
fn a_burst_of_10000_events_arrives_whole_and_in_order_while_commands_run() {
    let rig = start(true, |_, _| {});
    rig.state.register(&binding("a", "ctrl+k")).unwrap();

    let keys = rig.keys.clone();
    let typing = std::thread::spawn(move || {
        for i in 0..10_000 {
            assert!(keys.send(ctrl(Key::K, i % 2 == 0)));
        }
    });
    let other = binding("b", "ctrl+j");
    for _ in 0..50 {
        rig.state.register(&other).unwrap();
        rig.state.unregister(&other).unwrap();
    }
    typing.join().unwrap();

    for i in 0..10_000 {
        assert_eq!(rig.next(), ("a".to_string(), i % 2 == 0), "event {i}");
    }
    assert!(rig.stays_quiet());
}

#[test]
fn a_dead_tap_delivers_its_last_events_and_commands_still_work() {
    let rig = start(true, |_, _| {});
    rig.state.register(&binding("a", "ctrl+k")).unwrap();
    rig.keys.send(ctrl(Key::K, true));
    rig.keys.send(ctrl(Key::K, false));
    rig.keys.invalidate_tap();
    assert_eq!(rig.next(), pressed("a"));
    assert_eq!(rig.next(), released("a"));

    let state = rig.state;
    finishes(move || {
        state.register(&binding("b", "ctrl+j")).unwrap();
        state.unregister(&binding("a", "ctrl+k")).unwrap();
        drop(state);
    });
}

/// Fails if the manager thread goes back to checking for events on a timer.
#[test]
fn only_a_wake_or_a_command_makes_the_manager_look_for_events() {
    let rig = start(false, |_, _| {});
    rig.state.register(&binding("a", "ctrl+k")).unwrap();
    rig.keys.send(ctrl(Key::K, true));
    rig.matched.recv_timeout(DEADLINE).unwrap();
    assert!(rig.stays_quiet());

    rig.state.register(&binding("b", "ctrl+j")).unwrap();
    assert_eq!(rig.next(), pressed("a"));
}

#[test]
fn a_wake_does_not_keep_the_command_queue_open() {
    let (commands, manager) = mpsc::channel();
    let queue = super::ManagerQueue::new(commands);
    let wake = queue.waker();
    wake();
    drop(queue);
    wake();
    assert!(matches!(
        manager.recv(),
        Ok(super::ManagerCommand::HotkeyEventsReady)
    ));
    assert!(manager.recv().is_err());
}

struct Usage {
    context_switches: i64,
    instructions: u64,
    cpu: Duration,
}

fn usage() -> Usage {
    unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_SELF, &mut usage);
        let mut info: libc::rusage_info_v4 = std::mem::zeroed();
        libc::proc_pid_rusage(libc::getpid(), libc::RUSAGE_INFO_V4, (&raw mut info).cast());
        let time = |t: libc::timeval| Duration::new(t.tv_sec as u64, t.tv_usec as u32 * 1000);
        Usage {
            context_switches: usage.ru_nvcsw + usage.ru_nivcsw,
            instructions: info.ri_instructions,
            cpu: time(usage.ru_utime) + time(usage.ru_stime),
        }
    }
}

fn summary(label: &str, mut samples: Vec<Duration>) {
    samples.sort();
    let ms = |d: Duration| d.as_secs_f64() * 1e3;
    println!(
        "{label}: n={} min {:.3} median {:.3} p95 {:.3} max {:.3} ms",
        samples.len(),
        ms(samples[0]),
        ms(samples[samples.len() / 2]),
        ms(samples[samples.len() * 95 / 100]),
        ms(samples[samples.len() - 1]),
    );
}

/// Run alone, in release: `<test binary> shortcut_threads_bench --ignored --nocapture`.
#[test]
#[ignore = "a benchmark, run it alone in release"]
fn shortcut_threads_bench() {
    let rig = start(true, |_, _| {});
    rig.state.register(&binding("a", "ctrl+k")).unwrap();
    std::thread::sleep(Duration::from_millis(500));

    let before = usage();
    let idle = Duration::from_secs(3);
    std::thread::sleep(idle);
    let after = usage();
    let seconds = idle.as_secs_f64();
    println!(
        "idle: {:.1} context switches/s, {:.0} instructions/s, {:.0} us CPU/s",
        (after.context_switches - before.context_switches) as f64 / seconds,
        (after.instructions - before.instructions) as f64 / seconds,
        (after.cpu - before.cpu).as_secs_f64() * 1e6 / seconds,
    );

    let (mut presses, mut releases) = (Vec::new(), Vec::new());
    for i in 0..200_u64 {
        // Uneven gaps, so the samples don't line up with a polling loop.
        std::thread::sleep(Duration::from_micros(15_000 + (i * 7_919) % 13_000));
        let is_press = i % 2 == 0;
        let sent = Instant::now();
        rig.keys.send(ctrl(Key::K, is_press));
        let seen = rig.seen.recv_timeout(DEADLINE).unwrap();
        let samples = if is_press {
            &mut presses
        } else {
            &mut releases
        };
        samples.push(seen.at - sent);
    }
    summary("press to handler", presses);
    summary("release to handler", releases);

    let bursts = (0..9).map(|_| {
        let started = Instant::now();
        for i in 0..10_000 {
            rig.keys.send(ctrl(Key::K, i % 2 == 0));
        }
        let mut last = started;
        for _ in 0..10_000 {
            last = rig.seen.recv_timeout(DEADLINE).unwrap().at;
        }
        last - started
    });
    summary("10,000 events", bursts.collect());

    let commands = (0..50).map(|_| {
        std::thread::sleep(Duration::from_millis(7));
        let started = Instant::now();
        rig.state.register(&binding("b", "ctrl+j")).unwrap();
        started.elapsed()
    });
    summary("register", commands.collect());

    let drops = (0..9).map(|_| {
        let rig = start(true, |_, _| {});
        std::thread::sleep(Duration::from_millis(33));
        let started = Instant::now();
        drop(rig.state);
        started.elapsed()
    });
    summary("drop", drops.collect());
}
