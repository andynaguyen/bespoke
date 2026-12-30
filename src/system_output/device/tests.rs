//! The expected reads and writes come from Apple's own handlers for `get volume settings` and
//! `set volume` (StandardAdditions.osax, macOS 26.5), run against a fake CoreAudio with the same
//! devices.

use super::*;
use crate::system_output::Lowering;
use std::cell::{Cell, RefCell};

const SPEAKER: AudioObjectID = 9;
const OTHER: AudioObjectID = 7;

struct Control {
    property: Property,
    settable: bool,
    value: Cell<u32>,
    landing: Cell<Option<(Instant, u32)>>,
}

/// A Mac whose devices have only the controls a test adds.
#[derive(Default)]
struct Fake {
    controls: Vec<Control>,
    writes: RefCell<Vec<String>>,
    refuses_writes: bool,
    lands_after: Duration,
}

impl Fake {
    fn outputs(output: AudioObjectID, system: AudioObjectID) -> Self {
        Self::default()
            .with(
                Property::of_system(kAudioHardwarePropertyDefaultOutputDevice),
                true,
                output,
            )
            .with(
                Property::of_system(kAudioHardwarePropertyDefaultSystemOutputDevice),
                true,
                system,
            )
    }

    fn one_output() -> Self {
        Self::outputs(SPEAKER, SPEAKER)
    }

    fn with(mut self, property: Property, settable: bool, value: u32) -> Self {
        self.controls.push(Control {
            property,
            settable,
            value: Cell::new(value),
            landing: Cell::new(None),
        });
        self
    }

    fn volume(self, device: AudioObjectID, element: u32, settable: bool, level: f32) -> Self {
        self.with(Property::volume(device, element), settable, level.to_bits())
    }

    fn mute(self, device: AudioObjectID, settable: bool, muted: u32) -> Self {
        self.with(Property::mute(device), settable, muted)
    }

    fn control(&self, property: Property) -> Option<&Control> {
        self.controls.iter().find(|c| c.property == property)
    }

    fn plug_in(&self, device: AudioObjectID) {
        for selector in [
            kAudioHardwarePropertyDefaultOutputDevice,
            kAudioHardwarePropertyDefaultSystemOutputDevice,
        ] {
            let control = self.control(Property::of_system(selector)).unwrap();
            control.value.set(device);
        }
    }
}

impl Hal for Fake {
    fn get(&self, property: Property) -> Option<u32> {
        let control = self.control(property)?;
        if let Some((lands_at, value)) = control.landing.get()
            && Instant::now() >= lands_at
        {
            control.value.set(value);
        }
        Some(control.value.get())
    }

    fn is_settable(&self, property: Property) -> Option<bool> {
        self.control(property).map(|c| c.settable)
    }

    fn set(&self, property: Property, value: u32) -> bool {
        let Property {
            object, element, ..
        } = property;
        self.writes
            .borrow_mut()
            .push(if property.selector == kAudioDevicePropertyMute {
                format!("{object} mute={value}")
            } else {
                format!("{object} volume.{element}={}", f32::from_bits(value))
            });
        if self.refuses_writes {
            return false;
        }
        let lands_at = Instant::now() + self.lands_after;
        self.control(property)
            .unwrap()
            .landing
            .set(Some((lands_at, value)));
        true
    }
}

fn read(fake: Fake) -> (Option<u8>, Option<bool>) {
    let Output { volume, muted } = Speakers::new(fake).read();
    (volume, muted)
}

fn writes(fake: Fake, change: Change) -> Vec<String> {
    let speakers = Speakers::new(fake);
    speakers.apply(change);
    speakers.hal.writes.take()
}

#[test]
fn reads_what_applescript_reads() {
    let one = Fake::one_output;
    let cases = [
        (
            "main volume",
            one().volume(9, 0, true, 0.33).mute(9, true, 0),
            (Some(33), Some(false)),
        ),
        (
            "muted",
            one().volume(9, 0, true, 0.0).mute(9, true, 1),
            (Some(0), Some(true)),
        ),
        (
            "the louder channel",
            one()
                .volume(9, 1, true, 0.3)
                .volume(9, 2, true, 0.6)
                .mute(9, true, 0),
            (Some(60), Some(false)),
        ),
        (
            "left channel only",
            one().volume(9, 1, true, 0.3).mute(9, true, 0),
            (None, Some(false)),
        ),
        (
            "right channel only",
            one().volume(9, 2, true, 0.3).mute(9, true, 0),
            (None, Some(false)),
        ),
        ("no controls, as on HDMI", one(), (None, None)),
        ("mute only", one().mute(9, true, 1), (None, Some(true))),
        (
            "volume only",
            one().volume(9, 0, true, 0.6),
            (Some(60), None),
        ),
        ("no output", Fake::default(), (None, None)),
        (
            "the default output, not the system output",
            Fake::outputs(SPEAKER, OTHER)
                .volume(9, 0, true, 0.6)
                .mute(9, true, 0)
                .volume(7, 0, true, 0.4)
                .mute(7, true, 1),
            (Some(60), Some(false)),
        ),
    ];
    for (name, fake, expected) in cases {
        assert_eq!(read(fake), expected, "{name}");
    }
}

#[test]
fn rounds_as_applescript_does() {
    for (level, percent) in [
        (0.004, 0),
        (0.005, 1),
        (0.145, 15),
        (0.155, 16),
        (0.4375, 44),
        (0.505, 51),
        (0.9949, 99),
        (0.995, 100),
        (1.0, 100),
    ] {
        let fake = Fake::one_output().volume(SPEAKER, 0, true, level);
        assert_eq!(read(fake).0, Some(percent), "{level}");
    }
}

#[test]
fn every_percent_reads_back_as_written() {
    for percent in 0..=100 {
        let fake = Fake::one_output().volume(SPEAKER, 0, true, 0.5);
        let speakers = Speakers::new(fake);
        speakers.apply(Change::Volume(percent));
        *speakers.last_change.lock() = None;
        assert_eq!(speakers.read().volume, Some(percent));
    }
}

#[test]
fn writes_what_applescript_writes() {
    let one = Fake::one_output;
    let two = || {
        Fake::outputs(SPEAKER, OTHER)
            .volume(9, 0, true, 0.6)
            .mute(9, true, 0)
            .volume(7, 0, true, 0.4)
            .mute(7, true, 0)
    };
    let main = || one().volume(9, 0, true, 0.6).mute(9, true, 0);
    let refusing = |fake| Fake {
        refuses_writes: true,
        ..fake
    };
    let to_15 = Change::Volume(15);
    let cases: Vec<(&str, Fake, Change, &[&str])> = vec![
        ("main", main(), to_15, &["9 volume.0=0.15", "9 mute=0"]),
        (
            "zero mutes",
            main(),
            Change::Volume(0),
            &["9 volume.0=0", "9 mute=1"],
        ),
        (
            "mute leaves the volume alone",
            main(),
            Change::Mute(true),
            &["9 mute=1"],
        ),
        ("unmute", main(), Change::Mute(false), &["9 mute=0"]),
        (
            "a separate system output changes too",
            two(),
            to_15,
            &["9 volume.0=0.15", "9 mute=0", "7 volume.0=0.15", "7 mute=0"],
        ),
        (
            "a separate system output mutes too",
            two(),
            Change::Mute(true),
            &["9 mute=1", "7 mute=1"],
        ),
        (
            "channels",
            one()
                .volume(9, 1, true, 0.3)
                .volume(9, 2, true, 0.6)
                .mute(9, true, 0),
            to_15,
            &["9 volume.1=0.15", "9 volume.2=0.15", "9 mute=0"],
        ),
        (
            "left channel only",
            one().volume(9, 1, true, 0.3).mute(9, true, 0),
            to_15,
            &["9 volume.1=0.15"],
        ),
        (
            "right channel only",
            one().volume(9, 2, true, 0.3).mute(9, true, 0),
            to_15,
            &[],
        ),
        (
            "fixed right channel",
            one()
                .volume(9, 1, true, 0.3)
                .volume(9, 2, false, 0.6)
                .mute(9, true, 0),
            to_15,
            &["9 volume.1=0.15", "9 mute=0"],
        ),
        (
            "fixed left channel",
            one()
                .volume(9, 1, false, 0.3)
                .volume(9, 2, true, 0.6)
                .mute(9, true, 0),
            to_15,
            &["9 volume.2=0.15", "9 mute=0"],
        ),
        (
            "fixed main volume",
            one().volume(9, 0, false, 0.5).mute(9, true, 0),
            to_15,
            &[],
        ),
        (
            "everything fixed but mute",
            one()
                .volume(9, 0, false, 0.5)
                .volume(9, 1, false, 0.5)
                .volume(9, 2, false, 0.5)
                .mute(9, true, 0),
            to_15,
            &["9 mute=0"],
        ),
        ("no controls, volume", one(), to_15, &[]),
        ("no controls, mute", one(), Change::Mute(true), &[]),
        (
            "volume without mute",
            one().volume(9, 0, true, 0.6),
            to_15,
            &["9 volume.0=0.15"],
        ),
        (
            "fixed mute",
            one().volume(9, 0, true, 0.6).mute(9, false, 0),
            Change::Mute(true),
            &[],
        ),
        ("no output", Fake::default(), to_15, &[]),
        (
            "system output only",
            Fake::outputs(0, OTHER)
                .volume(7, 0, true, 0.4)
                .mute(7, true, 0),
            to_15,
            &["7 volume.0=0.15", "7 mute=0"],
        ),
        ("refused", refusing(main()), to_15, &["9 volume.0=0.15"]),
        (
            "refused channel",
            refusing(
                one()
                    .volume(9, 1, true, 0.6)
                    .volume(9, 2, true, 0.6)
                    .mute(9, true, 0),
            ),
            to_15,
            &["9 volume.1=0.15"],
        ),
    ];
    for (name, fake, change, expected) in cases {
        assert_eq!(writes(fake, change), expected, "{name}");
    }
}

fn lower(lowering: &mut Lowering, speakers: &Speakers<Fake>, percent: u8) {
    assert!(lowering.acquire(percent, || speakers.read(), |c| speakers.apply(c)));
}

fn release(lowering: &mut Lowering, speakers: &Speakers<Fake>) {
    lowering.release(|| speakers.read(), |c| speakers.apply(c));
}

#[test]
fn a_change_that_lands_late_is_still_undone() {
    let speakers = Speakers::new(Fake {
        lands_after: SETTLE / 2,
        ..Fake::one_output()
            .volume(SPEAKER, 0, true, 0.6)
            .mute(SPEAKER, true, 0)
    });
    let mut lowering = Lowering::default();
    lower(&mut lowering, &speakers, 25);
    std::thread::sleep(SETTLE);
    release(&mut lowering, &speakers);
    assert_eq!(
        *speakers.hal.writes.borrow(),
        ["9 volume.0=0.15", "9 mute=0", "9 volume.0=0.6", "9 mute=0"]
    );
    assert_eq!(speakers.read().volume, Some(60));
}

#[test]
fn only_the_first_read_after_a_change_waits() {
    let speakers = Speakers::new(Fake::one_output().volume(SPEAKER, 0, true, 0.6));
    speakers.apply(Change::Volume(15));
    speakers.read();
    let started = Instant::now();
    speakers.read();
    assert!(started.elapsed() < SETTLE / 2);
}

#[test]
fn a_device_picked_during_the_recording_is_left_alone() {
    let speakers = Speakers::new(
        Fake::one_output()
            .volume(SPEAKER, 0, true, 0.6)
            .volume(OTHER, 0, true, 0.4),
    );
    let mut lowering = Lowering::default();
    lower(&mut lowering, &speakers, 25);
    speakers.hal.plug_in(OTHER);
    release(&mut lowering, &speakers);
    assert_eq!(speakers.read().volume, Some(40));
    assert_eq!(*speakers.hal.writes.borrow(), ["9 volume.0=0.15"]);
}

#[test]
fn an_output_that_disappears_is_left_alone() {
    let speakers = Speakers::new(Fake::one_output().volume(SPEAKER, 0, true, 0.6));
    let mut lowering = Lowering::default();
    lower(&mut lowering, &speakers, 25);
    speakers.hal.plug_in(0);
    release(&mut lowering, &speakers);
    assert_eq!(*speakers.hal.writes.borrow(), ["9 volume.0=0.15"]);
}

/// Only reads, so it leaves the volume alone.
#[test]
#[ignore = "benchmark; reads this Mac's output, and osascript must agree"]
fn reads_this_mac_as_osascript_does() {
    let script = "set s to get volume settings
        return (output volume of s as text) & \",\" & (output muted of s as text)";
    let osascript = || {
        let out = std::process::Command::new("osascript")
            .args(["-e", script])
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap()
    };
    let speakers = Speakers::new(CoreAudio);
    let Output { volume, muted } = speakers.read();
    let or_missing = |value: Option<String>| value.unwrap_or("missing value".into());
    let read = [
        or_missing(volume.map(|v| v.to_string())),
        or_missing(muted.map(|m| m.to_string())),
    ];
    assert_eq!(osascript().trim(), read.join(","));

    let median = |runs: usize, call: &dyn Fn()| {
        let mut times: Vec<_> = (0..runs)
            .map(|_| {
                let started = Instant::now();
                call();
                started.elapsed()
            })
            .collect();
        times.sort();
        (times[runs / 2], times[0])
    };
    println!(
        "osascript, median and min of 21: {:.3?}",
        median(21, &|| drop(osascript()))
    );
    println!(
        "CoreAudio, median and min of 201: {:.3?}",
        median(201, &|| _ = speakers.read())
    );
}
