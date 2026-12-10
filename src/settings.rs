use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::{fs, io};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use toml::Spanned;
use toml::de::{DeTable, DeValue, Error, ValueDeserializer};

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

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Settings {
    pub preferred_capture_source: Option<String>,
    pub capture_mode_by_source: BTreeMap<String, Mode>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub video_orientation_by_source: BTreeMap<String, Orientation>,
    pub video_scale_mode: Scale,
    pub window_layout: Layout,
    pub window_size: Option<[u32; 2]>,
    pub keep_screen_awake: bool,
    pub stats_visible: bool,
    pub stats_latency_expanded: bool,
    pub stats_audio_expanded: bool,
    pub audio_software_volume: f32,
    pub audio_software_muted: bool,
    pub audio_software_controls_only: bool,
    pub audio_mute_playback_on_connect: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            preferred_capture_source: None,
            capture_mode_by_source: BTreeMap::new(),
            video_orientation_by_source: BTreeMap::new(),
            video_scale_mode: Scale::default(),
            window_layout: Layout::default(),
            window_size: None,
            keep_screen_awake: true,
            stats_visible: false,
            stats_latency_expanded: false,
            stats_audio_expanded: false,
            audio_software_volume: 1.0,
            audio_software_muted: false,
            audio_software_controls_only: false,
            audio_mute_playback_on_connect: true,
        }
    }
}

#[derive(Debug)]
pub struct LoadError {
    pub path: PathBuf,
    pub detail: String,
}

impl Settings {
    pub fn load(path: Option<&Path>) -> Result<Self, LoadError> {
        let Some(path) = path else {
            return Ok(Self::default());
        };
        let error = |detail| LoadError {
            path: path.to_owned(),
            detail,
        };
        match fs::read_to_string(path) {
            Ok(data) => Self::parse(&data).map_err(|parse| error(describe(&data, &parse))),
            Err(read) if read.kind() == io::ErrorKind::InvalidData => Err(error(read.to_string())),
            Err(read) => {
                if read.kind() != io::ErrorKind::NotFound {
                    eprintln!("Could not read settings at {}: {read}", path.display());
                }
                Ok(Self::default())
            }
        }
    }

    fn parse(data: &str) -> Result<Self, Error> {
        // Parse the document before converting values so a conversion failure stays local.
        let mut values = DeTable::parse(data)?.into_inner();
        let mut value = |key: &str| values.remove(key);
        let defaults = Self::default();
        Ok(Self {
            preferred_capture_source: value("preferred_capture_source").and_then(parse_value),
            capture_mode_by_source: parse_entries(value("capture_mode_by_source"), parse_mode),
            video_orientation_by_source: parse_entries(
                value("video_orientation_by_source"),
                parse_orientation,
            ),
            video_scale_mode: value("video_scale_mode")
                .and_then(parse_enum)
                .unwrap_or(defaults.video_scale_mode),
            window_layout: value("window_layout")
                .and_then(parse_enum)
                .unwrap_or(defaults.window_layout),
            window_size: value("window_size").and_then(|value| {
                let [_, _] = value.get_ref().as_array()?.as_ref() else {
                    return None;
                };
                parse_value(value).filter(|size: &[u32; 2]| !size.contains(&0))
            }),
            keep_screen_awake: value("keep_screen_awake")
                .and_then(parse_value)
                .unwrap_or(defaults.keep_screen_awake),
            stats_visible: value("stats_visible")
                .and_then(parse_value)
                .unwrap_or(defaults.stats_visible),
            stats_latency_expanded: value("stats_latency_expanded")
                .and_then(parse_value)
                .unwrap_or(defaults.stats_latency_expanded),
            stats_audio_expanded: value("stats_audio_expanded")
                .and_then(parse_value)
                .unwrap_or(defaults.stats_audio_expanded),
            audio_software_volume: value("audio_software_volume")
                .and_then(parse_value::<f64>)
                .filter(|volume| (0.0..=1.0).contains(volume))
                .map_or(defaults.audio_software_volume, |volume| volume as f32),
            audio_software_muted: value("audio_software_muted")
                .and_then(parse_value)
                .unwrap_or(defaults.audio_software_muted),
            audio_software_controls_only: value("audio_software_controls_only")
                .and_then(parse_value)
                .unwrap_or(defaults.audio_software_controls_only),
            audio_mute_playback_on_connect: value("audio_mute_playback_on_connect")
                .and_then(parse_value)
                .unwrap_or(defaults.audio_mute_playback_on_connect),
        })
    }
}

/// Describes a syntax error in `data` by the line and column where it
/// starts. The parser's own description quotes the line with a caret under
/// the column, which lines up only in a monospace font.
fn describe(data: &str, error: &Error) -> String {
    let message = error.message().trim();
    let Some(before) = error.span().and_then(|span| data.get(..span.start)) else {
        return message.to_owned();
    };
    let line = before.matches('\n').count() + 1;
    let column = before
        .rsplit('\n')
        .next()
        .map_or(0, |line| line.chars().count())
        + 1;
    format!("Line {line}, column {column}: {message}")
}

fn parse_value<T: DeserializeOwned>(value: Spanned<DeValue<'_>>) -> Option<T> {
    T::deserialize(ValueDeserializer::from(value)).ok()
}

fn parse_enum<T: DeserializeOwned>(value: Spanned<DeValue<'_>>) -> Option<T> {
    value.get_ref().as_str()?;
    parse_value(value)
}

fn parse_entries<T>(
    value: Option<Spanned<DeValue<'_>>>,
    parse: impl Fn(Spanned<DeValue<'_>>) -> Option<T>,
) -> BTreeMap<String, T> {
    let Some(DeValue::Table(entries)) = value.map(Spanned::into_inner) else {
        return BTreeMap::new();
    };
    entries
        .into_iter()
        .filter_map(|(source, entry)| {
            parse(entry).map(|entry| (source.into_inner().into_owned(), entry))
        })
        .collect()
}

fn keep_keys(table: &mut DeTable<'_>, keys: &[&str]) {
    // TOML tries to convert even values that Serde ignores. Drop unknown keys first.
    let unknown: Vec<_> = table
        .keys()
        .map(|key| key.get_ref())
        .filter(|key| !keys.contains(&key.as_ref()))
        .cloned()
        .collect();
    for key in unknown {
        table.remove(key.as_ref());
    }
}

fn parse_mode(mut value: Spanned<DeValue<'_>>) -> Option<Mode> {
    let DeValue::Table(entry) = value.get_mut() else {
        return None;
    };
    entry.get("pixel")?.get_ref().as_str()?;
    let DeValue::Table(interval) = entry.get_mut("interval")?.get_mut() else {
        return None;
    };
    keep_keys(interval, &["numerator", "denominator"]);
    keep_keys(entry, &["pixel", "width", "height", "interval"]);
    let mode: Mode = parse_value(value)?;
    (mode.width != 0
        && mode.height != 0
        && mode.interval.numerator != 0
        && mode.interval.denominator != 0)
        .then_some(mode)
}

fn parse_orientation(mut value: Spanned<DeValue<'_>>) -> Option<Orientation> {
    let DeValue::Table(entry) = value.get_mut() else {
        return None;
    };
    if let Some(rotation) = entry.get("rotation") {
        rotation.get_ref().as_str()?;
    }
    keep_keys(entry, &["rotation", "flip_horizontal", "flip_vertical"]);
    parse_value(value)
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
    use toml::Table;

    #[test]
    fn descriptive_keys_round_trip_with_the_existing_nested_schema() {
        let data = "
            preferred_capture_source = 'Capture A'
            video_scale_mode = 'integer'
            window_layout = 'immersive'
            window_size = [0x438, +720]
            keep_screen_awake = false
            stats_visible = true
            stats_latency_expanded = true
            stats_audio_expanded = true
            audio_software_volume = 0.25
            audio_software_muted = true
            audio_software_controls_only = true
            audio_mute_playback_on_connect = false

            [capture_mode_by_source.'Capture A']
            pixel = 'mjpeg'
            width = 1_920
            height = 1080
            interval = { numerator = 1001, denominator = 60_000 }

            [video_orientation_by_source.'Capture B']
            rotation = '270'
            flip_horizontal = true
            flip_vertical = false
        ";
        let settings = Settings::parse(data).unwrap();
        let interval = settings.capture_mode_by_source["Capture A"].interval;
        assert_eq!((interval.numerator, interval.denominator), (1001, 60000));
        assert_eq!(
            settings.video_orientation_by_source["Capture B"],
            Orientation {
                rotation: Rotation::Deg270,
                flip_horizontal: true,
                flip_vertical: false,
            }
        );
        let saved = toml::to_string_pretty(&settings).unwrap();
        assert_eq!(Settings::parse(&saved).unwrap(), settings);
        assert_eq!(
            toml::from_str::<Table>(&saved).unwrap(),
            toml::from_str::<Table>(data).unwrap()
        );
    }

    #[test]
    fn retired_keys_and_unknown_settings_are_ignored() {
        let settings = Settings::parse(
            "
            source = 'Capture A'
            modes = { 'Capture A' = { pixel = 'mjpeg', width = 640, height = 480, interval = { numerator = 1, denominator = 30 } } }
            orientations = { 'Capture A' = { rotation = '90' } }
            scale = 'fill'
            layout = 'immersive'
            inhibit = false
            stats = true
            breakdown = true
            audio_breakdown = true
            volume = 0.25
            muted = true
            force_software_volume = true
            mute_on_connect = false
            unrelated = 'ignored'
            ",
        )
        .unwrap();
        assert_eq!(settings, Settings::default());
        let saved = toml::to_string_pretty(&settings).unwrap();
        assert!(!saved.contains("video_orientation_by_source"));
        assert!(saved.contains("audio_mute_playback_on_connect = true"));
    }

    #[test]
    fn preferred_capture_source_requires_a_string() {
        let settings = Settings::parse("preferred_capture_source = 2026-12-01").unwrap();
        assert_eq!(settings.preferred_capture_source, None);
        let settings = Settings::parse("preferred_capture_source = '2026-12-01'").unwrap();
        assert_eq!(
            settings.preferred_capture_source.as_deref(),
            Some("2026-12-01")
        );
    }

    #[test]
    fn invalid_values_only_discard_the_affected_setting_or_device() {
        let data = "
            preferred_capture_source = 7
            video_scale_mode = 'native'
            window_layout = { immersive = {} }
            window_size = [640, 0]
            keep_screen_awake = false
            stats_visible = 'true'
            stats_audio_expanded = true
            audio_software_volume = 1e400

            [capture_mode_by_source]
            'Broken entry' = 8
            'Wrong pixel shape' = { pixel = { mjpeg = {} }, width = 640, height = 480, interval = { numerator = 1, denominator = 30 } }
            'Wrong interval shape' = { pixel = 'mjpeg', width = 640, height = 480, interval = [1, 30] }
            'Zero interval' = { pixel = 'mjpeg', width = 640, height = 480, interval = { numerator = 1, denominator = 0 } }
            'Zero width' = { pixel = 'mjpeg', width = 0, height = 480, interval = { numerator = 1, denominator = 30 } }
            'Overflowing width' = { pixel = 'mjpeg', width = 4294967296, height = 480, interval = { numerator = 1, denominator = 30 } }
            'Valid mode' = { pixel = 'yuyv', width = 640, height = 480, interval = { numerator = 1, denominator = 30, unknown = 1e400 }, unknown = [1e400] }

            [video_orientation_by_source]
            'Broken entry' = ['90', false, false]
            'Wrong rotation' = { rotation = 90 }
            'Wrong rotation shape' = { rotation = { 90 = {} } }
            'Wrong flip' = { flip_vertical = 1 }
            'Valid orientation' = { rotation = '90', flip_vertical = true, unknown = 1e400 }
        ";
        let settings = Settings::parse(data).unwrap();
        assert_eq!(settings.preferred_capture_source, None);
        assert_eq!(settings.video_scale_mode, Scale::Native);
        assert_eq!(settings.window_layout, Layout::Framed);
        assert_eq!(settings.window_size, None);
        assert!(!settings.keep_screen_awake);
        assert!(!settings.stats_visible);
        assert!(settings.stats_audio_expanded);
        assert_eq!(settings.audio_software_volume, 1.0);
        assert_eq!(
            settings.capture_mode_by_source.keys().collect::<Vec<_>>(),
            ["Valid mode"]
        );
        assert_eq!(
            settings
                .video_orientation_by_source
                .keys()
                .collect::<Vec<_>>(),
            ["Valid orientation"]
        );
        assert!(settings.video_orientation_by_source["Valid orientation"].flip_vertical);
        let saved = toml::to_string_pretty(&settings).unwrap();
        assert!(!saved.contains("unknown"));
        assert_eq!(Settings::parse(&saved).unwrap(), settings);
    }

    #[test]
    fn datetime_sentinel_is_an_ordinary_table_key() {
        let data = "
            unknown = { '$__toml_private_datetime' = 0 }
            stats_visible = true

            [video_orientation_by_source]
            '$__toml_private_datetime' = { rotation = '90' }
            'Capture A' = { flip_vertical = true, unknown = { '$__toml_private_datetime' = 0 } }
        ";
        let settings = Settings::parse(data).unwrap();
        assert!(settings.stats_visible);
        assert_eq!(settings.video_orientation_by_source.len(), 2);
        assert_eq!(
            settings.video_orientation_by_source["$__toml_private_datetime"].rotation,
            Rotation::Deg90
        );
        assert!(settings.video_orientation_by_source["Capture A"].flip_vertical);
    }

    #[test]
    fn syntax_errors_name_the_line_and_column() {
        for (data, detail) in [
            ("stats_visible = true\nunknown = @\n", "Line 2, column 11: "),
            ("a = 'caf\u{e9}' x\n", "Line 1, column 12: "),
        ] {
            let error = Settings::parse(data).unwrap_err();
            let detail = format!("{detail}{}", error.message().trim());
            assert_eq!(describe(data, &error), detail);
        }
    }

    #[test]
    fn software_volume_accepts_only_numbers_in_the_unit_interval() {
        for (value, expected) in [
            ("0", 0.0),
            ("0.0", 0.0),
            ("0.5", 0.5),
            ("1.0", 1.0),
            ("-0.01", 1.0),
            ("1.0000000001", 1.0),
            ("-inf", 1.0),
            ("+inf", 1.0),
            ("nan", 1.0),
            ("'0.5'", 1.0),
        ] {
            let settings = Settings::parse(&format!("audio_software_volume = {value}")).unwrap();
            assert_eq!(settings.audio_software_volume, expected);
        }
    }
}
