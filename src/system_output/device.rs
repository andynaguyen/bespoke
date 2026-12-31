//! Reads and writes the output's volume and mute through CoreAudio, on the caller's thread.
//!
//! It uses the same properties, in the same order, as AppleScript's `get volume settings` and
//! `set volume`. A read looks at the default output. A write also goes to the system output, which
//! plays alerts, when that is another device.

use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::time::{Duration, Instant};

use objc2_core_audio::{
    AudioObjectGetPropertyData, AudioObjectID, AudioObjectIsPropertySettable,
    AudioObjectPropertyAddress, AudioObjectSetPropertyData, kAudioDevicePropertyMute,
    kAudioDevicePropertyVolumeScalar, kAudioHardwarePropertyDefaultOutputDevice,
    kAudioHardwarePropertyDefaultSystemOutputDevice, kAudioObjectPropertyElementMain,
    kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyScopeOutput, kAudioObjectSystemObject,
};
use parking_lot::Mutex;

use super::{Change, Output};

/// How long a change gets to land before the next read. CoreAudio applies changes asynchronously,
/// and `Lowering` compares a later read with the one it takes right after lowering.
const SETTLE: Duration = Duration::from_millis(100);

const LEFT: u32 = 1;
const RIGHT: u32 = 2;

/// A CoreAudio property with a 4-byte value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Property {
    object: AudioObjectID,
    selector: u32,
    scope: u32,
    element: u32,
}

impl Property {
    fn of_system(selector: u32) -> Self {
        Self {
            object: kAudioObjectSystemObject as AudioObjectID,
            selector,
            scope: kAudioObjectPropertyScopeGlobal,
            element: kAudioObjectPropertyElementMain,
        }
    }

    fn volume(device: AudioObjectID, element: u32) -> Self {
        Self {
            object: device,
            selector: kAudioDevicePropertyVolumeScalar,
            scope: kAudioObjectPropertyScopeOutput,
            element,
        }
    }

    fn mute(device: AudioObjectID) -> Self {
        Self {
            object: device,
            selector: kAudioDevicePropertyMute,
            scope: kAudioObjectPropertyScopeOutput,
            element: kAudioObjectPropertyElementMain,
        }
    }

    fn address(self) -> AudioObjectPropertyAddress {
        AudioObjectPropertyAddress {
            mSelector: self.selector,
            mScope: self.scope,
            mElement: self.element,
        }
    }
}

/// The CoreAudio calls behind `Speakers`. Values are the property's 4 bytes.
pub trait Hal {
    /// `None` when the device doesn't have the property.
    fn get(&self, property: Property) -> Option<u32>;
    /// `None` when the device doesn't have the property.
    fn is_settable(&self, property: Property) -> Option<bool>;
    /// Whether CoreAudio took the value.
    fn set(&self, property: Property, value: u32) -> bool;
}

pub struct CoreAudio;

impl Hal for CoreAudio {
    fn get(&self, property: Property) -> Option<u32> {
        let mut value = 0u32;
        let mut size = size_of::<u32>() as u32;
        // SAFETY: CoreAudio writes at most `size` bytes to `value`, and every pointer outlives
        // the call.
        let status = unsafe {
            AudioObjectGetPropertyData(
                property.object,
                NonNull::from(&property.address()),
                0,
                ptr::null(),
                NonNull::from(&mut size),
                NonNull::from(&mut value).cast::<c_void>(),
            )
        };
        (status == 0).then_some(value)
    }

    fn is_settable(&self, property: Property) -> Option<bool> {
        let mut settable = 0;
        // SAFETY: both pointers outlive the call.
        let status = unsafe {
            AudioObjectIsPropertySettable(
                property.object,
                NonNull::from(&property.address()),
                NonNull::from(&mut settable),
            )
        };
        (status == 0).then_some(settable != 0)
    }

    fn set(&self, property: Property, value: u32) -> bool {
        // SAFETY: `value` has the 4 bytes the call names, and every pointer outlives the call.
        let status = unsafe {
            AudioObjectSetPropertyData(
                property.object,
                NonNull::from(&property.address()),
                0,
                ptr::null(),
                size_of::<u32>() as u32,
                NonNull::from(&value).cast::<c_void>(),
            )
        };
        status == 0
    }
}

/// The Mac's current output, whichever device that is at each call.
pub struct Speakers<H> {
    hal: H,
    last_change: Mutex<Option<Instant>>,
}

impl<H: Hal> Speakers<H> {
    pub const fn new(hal: H) -> Self {
        Self {
            hal,
            last_change: Mutex::new(None),
        }
    }

    pub fn read(&self) -> Output {
        if let Some(changed) = *self.last_change.lock() {
            std::thread::sleep(SETTLE.saturating_sub(changed.elapsed()));
        }
        let Some(device) = self.device(kAudioHardwarePropertyDefaultOutputDevice) else {
            return Output::default();
        };
        Output {
            volume: self
                .volume(device)
                .map(|level| (level * 100.0).round() as u8),
            muted: self.hal.get(Property::mute(device)).map(|muted| muted == 1),
        }
    }

    pub fn apply(&self, change: Change) {
        let output = self.device(kAudioHardwarePropertyDefaultOutputDevice);
        let system = self
            .device(kAudioHardwarePropertyDefaultSystemOutputDevice)
            .filter(|system| Some(*system) != output);
        for device in output.into_iter().chain(system) {
            match change {
                Change::Mute(muted) => self.set_mute(device, muted),
                Change::Volume(percent) => {
                    self.set_volume(device, f32::from(percent.min(100)) / 100.0)
                }
            }
        }
        *self.last_change.lock() = Some(Instant::now());
    }

    fn device(&self, selector: u32) -> Option<AudioObjectID> {
        self.hal
            .get(Property::of_system(selector))
            .filter(|device| *device != 0)
    }

    fn volume(&self, device: AudioObjectID) -> Option<f32> {
        let level = |element| {
            self.hal
                .get(Property::volume(device, element))
                .map(f32::from_bits)
        };
        level(kAudioObjectPropertyElementMain).or_else(|| Some(level(LEFT)?.max(level(RIGHT)?)))
    }

    /// Sets the main volume, or both channels on a device without one. Then it unmutes the device,
    /// or mutes it at 0, as `set volume` does.
    fn set_volume(&self, device: AudioObjectID, level: f32) {
        let set = |element| {
            self.hal
                .set(Property::volume(device, element), level.to_bits())
        };
        let settable = |element| self.hal.is_settable(Property::volume(device, element));
        let set_channel = |element| settable(element).is_some_and(|can| !can || set(element));
        let done = if settable(kAudioObjectPropertyElementMain) == Some(true) {
            set(kAudioObjectPropertyElementMain)
        } else {
            set_channel(LEFT) && set_channel(RIGHT)
        };
        if done {
            self.set_mute(device, level == 0.0);
        }
    }

    fn set_mute(&self, device: AudioObjectID, muted: bool) {
        let mute = Property::mute(device);
        if self.hal.is_settable(mute) == Some(true) {
            self.hal.set(mute, u32::from(muted));
        }
    }
}

#[cfg(test)]
mod tests;
