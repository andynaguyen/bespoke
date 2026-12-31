use crate::app_handle::AppHandle;
use crate::audio_toolkit::list_output_devices;
use crate::settings::SoundTheme;
use crate::settings::{self, AppSettings};
use log::{debug, error, warn};
use rodio::OutputStreamBuilder;
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::thread;

pub enum SoundType {
    Start,
    Stop,
}

fn resolve_sound_path(
    app: &AppHandle,
    settings: &AppSettings,
    sound_type: SoundType,
) -> Option<PathBuf> {
    let sound_file = get_sound_path(settings, sound_type);
    let base_dir = get_sound_base_dir(settings);
    app.path().resolve(&sound_file, base_dir).ok()
}

fn get_sound_path(settings: &AppSettings, sound_type: SoundType) -> String {
    match (settings.sound_theme, sound_type) {
        (SoundTheme::Custom, SoundType::Start) => "custom_start.wav".to_string(),
        (SoundTheme::Custom, SoundType::Stop) => "custom_stop.wav".to_string(),
        (_, SoundType::Start) => settings.sound_theme.to_start_path(),
        (_, SoundType::Stop) => settings.sound_theme.to_stop_path(),
    }
}

fn get_sound_base_dir(settings: &AppSettings) -> crate::app_handle::BaseDirectory {
    match settings.sound_theme {
        SoundTheme::Custom => crate::app_handle::BaseDirectory::AppData,
        _ => crate::app_handle::BaseDirectory::Resource,
    }
}

pub fn play_feedback_sound(app: &AppHandle, sound_type: SoundType) {
    let settings = settings::get_settings(app);
    if settings.audio_feedback {
        let app = app.clone();
        thread::spawn(move || play_sound(&app, settings, sound_type));
    }
}

pub fn play_feedback_sound_blocking(app: &AppHandle, sound_type: SoundType) {
    let settings = settings::get_settings(app);
    if settings.audio_feedback {
        play_sound(app, settings, sound_type);
    }
}

pub fn play_test_sound(app: &AppHandle, sound_type: SoundType) {
    play_sound(app, settings::get_settings(app), sound_type);
}

fn play_sound(app: &AppHandle, settings: AppSettings, sound_type: SoundType) {
    let Some(path) = resolve_sound_path(app, &settings, sound_type) else {
        return;
    };
    let volume = settings.audio_feedback_volume;
    if let Err(e) = play_audio_file(&path, settings.selected_output_device, volume) {
        error!("Failed to play sound '{}': {}", path.display(), e);
    }
}

fn play_audio_file(
    path: &Path,
    selected_device: Option<String>,
    volume: f32,
) -> Result<(), Box<dyn std::error::Error>> {
    let device = match selected_device.filter(|name| name != "Default") {
        Some(name) => {
            let found = list_output_devices()?.into_iter().find(|d| d.name == name);
            if found.is_none() {
                warn!("Device '{}' not found, using default device", name);
            }
            found
        }
        None => {
            debug!("Using default device");
            None
        }
    };
    let stream_builder = match device {
        Some(found) => OutputStreamBuilder::from_device(found.device)?,
        None => OutputStreamBuilder::from_default_device()?,
    };
    let stream_handle = stream_builder.open_stream()?;
    let mixer = stream_handle.mixer();

    let file = File::open(path)?;
    let buf_reader = BufReader::new(file);

    let sink = rodio::play(mixer, buf_reader)?;
    sink.set_volume(volume);
    sink.sleep_until_end();

    Ok(())
}
