use crate::app_handle::AppHandle;
use crate::audio_toolkit::audio::{
    AudioRecorder, CpalDeviceInfo, list_input_devices, list_output_devices,
};
use crate::managers::audio::AudioRecordingManager;
use crate::settings;
use serde::Serialize;
use std::sync::Arc;

#[derive(Serialize, Clone, Copy, Default)]
pub struct CustomSounds {
    pub start: bool,
    pub stop: bool,
}

fn custom_sound_exists(app: &AppHandle, sound_type: &str) -> bool {
    app.path()
        .app_data_dir()
        .is_ok_and(|dir| dir.join(format!("custom_{sound_type}.wav")).exists())
}

pub fn check_custom_sounds(app: AppHandle) -> CustomSounds {
    CustomSounds {
        start: custom_sound_exists(&app, "start"),
        stop: custom_sound_exists(&app, "stop"),
    }
}

pub async fn update_microphone_mode(app: AppHandle, always_on: bool) -> Result<(), String> {
    settings::update(&app, |settings| settings.always_on_microphone = always_on);

    let rm = app.state::<Arc<AudioRecordingManager>>().inner().clone();
    tokio::task::spawn_blocking(move || rm.update_always_on(always_on))
        .await
        .map_err(|e| format!("audio task join failed: {}", e))?
        .map_err(|e| format!("Failed to update microphone mode: {}", e))
}

pub async fn get_available_microphones() -> Result<Vec<String>, String> {
    list_devices(list_input_devices, "Failed to list audio devices").await
}

async fn list_devices(
    list: fn() -> Result<Vec<CpalDeviceInfo>, Box<dyn std::error::Error>>,
    failure: &'static str,
) -> Result<Vec<String>, String> {
    tokio::task::spawn_blocking(move || {
        let devices = list().map_err(|e| format!("{failure}: {e}"))?;
        Ok(devices.into_iter().map(|d| d.name).collect())
    })
    .await
    .map_err(|e| format!("audio task join failed: {}", e))?
}

pub async fn set_microphone_priority(app: AppHandle, priority: Vec<String>) -> Result<(), String> {
    settings::update(&app, |settings| settings.microphone_priority = priority);

    let rm = app.state::<Arc<AudioRecordingManager>>().inner().clone();
    tokio::task::spawn_blocking(move || rm.update_selected_device())
        .await
        .map_err(|e| format!("audio task join failed: {}", e))?
        .map_err(|e| format!("Failed to update selected device: {}", e))
}

pub async fn get_available_output_devices() -> Result<Vec<String>, String> {
    list_devices(list_output_devices, "Failed to list output devices").await
}

pub async fn get_microphone_channels(device_name: String) -> Result<u16, String> {
    tokio::task::spawn_blocking(move || {
        use cpal::traits::HostTrait;

        let device = if device_name.eq_ignore_ascii_case("default") {
            cpal::default_host().default_input_device()
        } else {
            list_input_devices()
                .map_err(|e| format!("Failed to list audio devices: {e}"))?
                .into_iter()
                .find(|device| device.name == device_name)
                .map(|device| device.device)
        };

        match device {
            Some(device) => AudioRecorder::preferred_input_channel_count(&device)
                .map_err(|e| format!("Failed to get microphone config: {e}")),
            None => Ok(1),
        }
    })
    .await
    .map_err(|e| format!("audio task join failed: {e}"))?
}

pub async fn set_selected_channel(app: AppHandle, channel: Option<u16>) -> Result<(), String> {
    let manager = app.state::<Arc<AudioRecordingManager>>().inner().clone();
    tokio::task::spawn_blocking(move || manager.update_selected_channel(channel))
        .await
        .map_err(|e| format!("audio task join failed: {e}"))?
        .map_err(|e| format!("Failed to update channel selection: {e}"))?;

    settings::update(&app, |settings| settings.selected_channel = channel);
    Ok(())
}
