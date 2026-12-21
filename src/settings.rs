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

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Settings {
    #[serde(skip_serializing_if = "Option::is_none")]
    preferred_capture_source: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    capture_mode_by_source: BTreeMap<String, Mode>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    video_orientation_by_source: BTreeMap<String, Orientation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    video_scale_mode: Option<Scale>,
    #[serde(skip_serializing_if = "Option::is_none")]
    window_layout: Option<Layout>,
    #[serde(skip_serializing_if = "Option::is_none")]
    window_size: Option<[u32; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    keep_screen_awake: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stats_visible: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stats_latency_expanded: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stats_audio_expanded: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    audio_software_volume: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    audio_software_muted: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    audio_software_controls_only: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    audio_mute_playback_on_connect: Option<bool>,
}

#[derive(Debug)]
pub struct LoadError {
    pub path: PathBuf,
    pub detail: String,
}

impl Settings {
    pub fn video_scale_mode(&self) -> Scale {
        self.video_scale_mode.unwrap_or_default()
    }

    pub fn set_video_scale_mode(&mut self, video_scale_mode: Scale) {
        self.video_scale_mode = Some(video_scale_mode);
    }

    pub fn window_layout(&self) -> Layout {
        self.window_layout.unwrap_or_default()
    }

    pub fn set_window_layout(&mut self, window_layout: Layout) {
        self.window_layout = Some(window_layout);
    }

    pub fn keep_screen_awake(&self) -> bool {
        self.keep_screen_awake.unwrap_or(true)
    }

    pub fn set_keep_screen_awake(&mut self, keep_screen_awake: bool) {
        self.keep_screen_awake = Some(keep_screen_awake);
    }

    pub fn stats_visible(&self) -> bool {
        self.stats_visible.unwrap_or_default()
    }

    pub fn set_stats_visible(&mut self, stats_visible: bool) {
        self.stats_visible = Some(stats_visible);
    }

    pub fn stats_latency_expanded(&self) -> bool {
        self.stats_latency_expanded.unwrap_or_default()
    }

    pub fn set_stats_latency_expanded(&mut self, stats_latency_expanded: bool) {
        self.stats_latency_expanded = Some(stats_latency_expanded);
    }

    pub fn stats_audio_expanded(&self) -> bool {
        self.stats_audio_expanded.unwrap_or_default()
    }

    pub fn set_stats_audio_expanded(&mut self, stats_audio_expanded: bool) {
        self.stats_audio_expanded = Some(stats_audio_expanded);
    }

    pub fn audio_software_volume(&self) -> f32 {
        self.audio_software_volume.unwrap_or(1.0)
    }

    pub fn set_audio_software_volume(&mut self, audio_software_volume: f32) {
        self.audio_software_volume = Some(audio_software_volume);
    }

    pub fn audio_software_muted(&self) -> bool {
        self.audio_software_muted.unwrap_or_default()
    }

    pub fn set_audio_software_muted(&mut self, audio_software_muted: bool) {
        self.audio_software_muted = Some(audio_software_muted);
    }

    pub fn audio_software_controls_only(&self) -> bool {
        self.audio_software_controls_only.unwrap_or_default()
    }

    pub fn set_audio_software_controls_only(&mut self, audio_software_controls_only: bool) {
        self.audio_software_controls_only = Some(audio_software_controls_only);
    }

    pub fn audio_mute_playback_on_connect(&self) -> bool {
        self.audio_mute_playback_on_connect.unwrap_or(true)
    }

    pub fn set_audio_mute_playback_on_connect(&mut self, audio_mute_playback_on_connect: bool) {
        self.audio_mute_playback_on_connect = Some(audio_mute_playback_on_connect);
    }

    pub fn window_size(&self) -> Option<[u32; 2]> {
        self.window_size
    }

    pub fn set_window_size(&mut self, size: [u32; 2]) {
        self.window_size = Some(size);
    }

    pub fn preferred_capture_source(&self) -> Option<&str> {
        self.preferred_capture_source.as_deref()
    }

    pub fn set_preferred_capture_source(&mut self, source: String) {
        self.preferred_capture_source = Some(source);
    }

    pub fn capture_modes(&self) -> &BTreeMap<String, Mode> {
        &self.capture_mode_by_source
    }

    pub fn set_capture_mode(&mut self, source: String, mode: Mode) {
        self.capture_mode_by_source.insert(source, mode);
    }

    pub fn forget_mode(&mut self, source: &str, mode: Mode) -> bool {
        if self.capture_mode_by_source.get(source) != Some(&mode) {
            return false;
        }
        self.capture_mode_by_source.remove(source);
        true
    }

    pub fn orientation(&self, source: &str) -> Orientation {
        self.video_orientation_by_source
            .get(source)
            .copied()
            .unwrap_or_default()
    }

    pub fn set_orientation(&mut self, source: String, orientation: Orientation) {
        self.video_orientation_by_source.insert(source, orientation);
    }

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
        Ok(Self {
            preferred_capture_source: value("preferred_capture_source").and_then(parse_value),
            capture_mode_by_source: parse_entries(value("capture_mode_by_source"), parse_mode),
            video_orientation_by_source: parse_entries(
                value("video_orientation_by_source"),
                parse_orientation,
            ),
            video_scale_mode: value("video_scale_mode").and_then(parse_enum),
            window_layout: value("window_layout").and_then(parse_enum),
            window_size: value("window_size").and_then(|value| {
                let [_, _] = value.get_ref().as_array()?.as_ref() else {
                    return None;
                };
                parse_value(value).filter(|size: &[u32; 2]| !size.contains(&0))
            }),
            keep_screen_awake: value("keep_screen_awake").and_then(parse_value),
            stats_visible: value("stats_visible").and_then(parse_value),
            stats_latency_expanded: value("stats_latency_expanded").and_then(parse_value),
            stats_audio_expanded: value("stats_audio_expanded").and_then(parse_value),
            audio_software_volume: value("audio_software_volume")
                .and_then(parse_value::<f64>)
                .filter(|volume| (0.0..=1.0).contains(volume))
                .map(|volume| volume as f32),
            audio_software_muted: value("audio_software_muted").and_then(parse_value),
            audio_software_controls_only: value("audio_software_controls_only")
                .and_then(parse_value),
            audio_mute_playback_on_connect: value("audio_mute_playback_on_connect")
                .and_then(parse_value),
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
    fn saves_explicit_defaults_and_omits_untouched_preferences() {
        let mut settings = Settings::parse("").unwrap();
        assert_eq!(settings.audio_software_volume(), 1.0);
        assert!(settings.keep_screen_awake());
        assert!(toml::to_string_pretty(&settings).unwrap().is_empty());

        settings.set_audio_software_volume(0.9);
        settings.set_audio_software_volume(1.0);
        let mut orientation = settings.orientation("camera");
        orientation.set_flip_vertical(true);
        orientation.set_flip_vertical(false);
        settings.set_orientation("camera".into(), orientation);

        let saved = toml::to_string_pretty(&settings).unwrap();
        let expected = "audio_software_volume = 1.0\n[video_orientation_by_source.camera]\nflip_vertical = false";
        assert_eq!(
            toml::from_str::<Table>(&saved).unwrap(),
            toml::from_str::<Table>(expected).unwrap()
        );
        assert_eq!(Settings::parse(&saved).unwrap(), settings);
    }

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
        let orientation = settings.orientation("Capture B");
        assert_eq!(orientation.rotation(), Rotation::Deg270);
        assert!(orientation.flip_horizontal());
        assert!(!orientation.flip_vertical());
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
        assert!(saved.is_empty());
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
        assert_eq!(settings.video_scale_mode(), Scale::Native);
        assert_eq!(settings.window_layout(), Layout::Framed);
        assert_eq!(settings.window_size, None);
        assert!(!settings.keep_screen_awake());
        assert!(!settings.stats_visible());
        assert!(settings.stats_audio_expanded());
        assert_eq!(settings.audio_software_volume(), 1.0);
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
        assert!(settings.video_orientation_by_source["Valid orientation"].flip_vertical());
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
        assert!(settings.stats_visible());
        assert_eq!(settings.video_orientation_by_source.len(), 2);
        assert_eq!(
            settings.video_orientation_by_source["$__toml_private_datetime"].rotation(),
            Rotation::Deg90
        );
        assert!(settings.video_orientation_by_source["Capture A"].flip_vertical());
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
            assert_eq!(settings.audio_software_volume(), expected);
        }
    }
}
