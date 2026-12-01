use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;

use serde::{Deserialize, Serialize};

use crate::capture::Mode;
use crate::orientation::Orientation;
use crate::scale::Scale;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Layout {
    #[default]
    Framed,
    Immersive,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub source: Option<String>,
    pub modes: BTreeMap<String, Mode>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub orientations: BTreeMap<String, Orientation>,
    pub scale: Scale,
    pub layout: Layout,
    pub window_size: Option<[u32; 2]>,
    pub stats: bool,
    pub muted: bool,
    pub volume: f32,
    pub breakdown: bool,
    pub audio_breakdown: bool,
    pub inhibit: bool,
    pub force_software_volume: bool,
    pub mute_on_connect: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            source: None,
            modes: BTreeMap::new(),
            orientations: BTreeMap::new(),
            scale: Scale::default(),
            layout: Layout::default(),
            window_size: None,
            stats: false,
            muted: false,
            volume: 1.0,
            breakdown: false,
            audio_breakdown: false,
            inhibit: true,
            force_software_volume: false,
            mute_on_connect: true,
        }
    }
}

impl Settings {
    pub fn load(path: Option<&Path>) -> Self {
        path.and_then(|path| fs::read_to_string(path).ok())
            .and_then(|data| toml::from_str(&data).ok())
            .unwrap_or_default()
    }
}

pub fn save_changes(path: Option<PathBuf>, changes: Receiver<Settings>) {
    let Some(path) = path else { return };
    let parent = path.parent().unwrap();
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    while let Ok(mut settings) = changes.recv() {
        while let Ok(newer) = changes.try_recv() {
            settings = newer;
        }
        let result = (|| {
            let data = toml::to_string_pretty(&settings)?;
            fs::create_dir_all(parent)?;
            fs::write(&temp, data)?;
            fs::rename(&temp, &path)?;
            Ok::<_, Box<dyn std::error::Error>>(())
        })();
        if let Err(error) = result {
            let _ = fs::remove_file(&temp);
            eprintln!("Could not save settings: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orientation::Rotation;

    #[test]
    fn existing_settings_start_muted_on_connect_and_preserve_an_opt_out() {
        let mut settings: Settings = toml::from_str("muted = false").unwrap();
        assert!(settings.mute_on_connect);
        settings.mute_on_connect = false;
        let saved = toml::to_string(&settings).unwrap();
        assert_eq!(toml::from_str::<Settings>(&saved).unwrap(), settings);
    }

    #[test]
    fn saved_modes_keep_the_interval_table() {
        let data = "
            [modes.'Capture A']
            pixel = 'mjpeg'
            width = 1920
            height = 1080
            interval = { numerator = 1001, denominator = 60000 }
        ";
        let settings: Settings = toml::from_str(data).unwrap();
        let interval = settings.modes["Capture A"].interval;
        assert_eq!((interval.numerator, interval.denominator), (1001, 60000));

        let original: toml::Table = toml::from_str(data).unwrap();
        let saved: toml::Table =
            toml::from_str(&toml::to_string_pretty(&settings).unwrap()).unwrap();
        assert_eq!(saved["modes"], original["modes"]);
    }

    #[test]
    fn orientations_round_trip_without_a_default_device_entry() {
        let mut settings: Settings = toml::from_str("source = 'Capture A'").unwrap();
        assert!(settings.orientations.is_empty());
        assert!(!toml::to_string(&settings).unwrap().contains("orientations"));

        settings.orientations.insert(
            "Capture B".into(),
            Orientation {
                rotation: Rotation::Deg270,
                flip_horizontal: true,
                flip_vertical: false,
            },
        );
        let saved = toml::to_string(&settings).unwrap();
        assert_eq!(toml::from_str::<Settings>(&saved).unwrap(), settings);
    }
}
