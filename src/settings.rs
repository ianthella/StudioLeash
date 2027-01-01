//! Persisted app settings (`settings.json` in the data folder). A
//! missing or corrupt file gives the defaults, with a note for the
//! Settings tab. Writes are atomic: a temp file, then a rename.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

/// Ask timeouts the Settings tab cycles through. The bridge caps the
/// timeout at 60 seconds wherever it is used.
pub const ASK_TIMEOUT_CHOICES: [u64; 4] = [15, 30, 45, 60];
pub const DEFAULT_ASK_TIMEOUT_SECS: u64 = 60;
pub const SETTINGS_FILE: &str = "settings.json";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// Check GitHub for updates at startup. Off by default.
    pub auto_update: bool,
    /// The first-launch question has been answered once.
    pub first_launch_done: bool,
    pub ask_timeout_secs: u64,
    /// Append the log to a file, with keys and the tunnel URL removed.
    pub save_logs_to_file: bool,
    /// Copy the invite to the clipboard when the tunnel comes up.
    pub copy_invite_on_start: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            auto_update: false,
            first_launch_done: false,
            ask_timeout_secs: DEFAULT_ASK_TIMEOUT_SECS,
            save_logs_to_file: false,
            copy_invite_on_start: true,
        }
    }
}

impl Settings {
    /// The next ask timeout after `current`, wrapping around.
    pub fn next_ask_timeout(current: u64) -> u64 {
        let index = ASK_TIMEOUT_CHOICES
            .iter()
            .position(|choice| *choice == current);
        match index {
            Some(index) => ASK_TIMEOUT_CHOICES[(index + 1) % ASK_TIMEOUT_CHOICES.len()],
            None => ASK_TIMEOUT_CHOICES[0],
        }
    }

    /// Parse the file text. Unknown or wrongly typed fields fall back
    /// to their defaults; the error is only for text that is not JSON
    /// at all.
    pub fn parse(text: &str) -> Result<Self, String> {
        let value: Value = serde_json::from_str(text)
            .map_err(|err| format!("settings file is not valid: {err}"))?;
        let defaults = Self::default();
        let ask = value
            .get("ask_timeout_secs")
            .and_then(Value::as_u64)
            .filter(|secs| ASK_TIMEOUT_CHOICES.contains(secs))
            .unwrap_or(defaults.ask_timeout_secs);
        Ok(Self {
            auto_update: value
                .get("auto_update")
                .and_then(Value::as_bool)
                .unwrap_or(defaults.auto_update),
            first_launch_done: value
                .get("first_launch_done")
                .and_then(Value::as_bool)
                .unwrap_or(defaults.first_launch_done),
            ask_timeout_secs: ask,
            save_logs_to_file: value
                .get("save_logs_to_file")
                .and_then(Value::as_bool)
                .unwrap_or(defaults.save_logs_to_file),
            copy_invite_on_start: value
                .get("copy_invite_on_start")
                .and_then(Value::as_bool)
                .unwrap_or(defaults.copy_invite_on_start),
        })
    }

    pub fn to_json(&self) -> String {
        let value = json!({
            "auto_update": self.auto_update,
            "first_launch_done": self.first_launch_done,
            "ask_timeout_secs": self.ask_timeout_secs,
            "save_logs_to_file": self.save_logs_to_file,
            "copy_invite_on_start": self.copy_invite_on_start,
        });
        let mut text = serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".to_owned());
        text.push('\n');
        text
    }
}

/// The settings plus the file they live in.
#[derive(Debug)]
pub struct SettingsStore {
    path: PathBuf,
    settings: Settings,
    note: Option<String>,
}

impl SettingsStore {
    /// Load from `dir`. Missing gives defaults silently; corrupt gives
    /// defaults with a note.
    pub fn load(dir: &Path) -> Self {
        let path = dir.join(SETTINGS_FILE);
        let (settings, note) = match std::fs::read_to_string(&path) {
            Ok(text) => match Settings::parse(&text) {
                Ok(settings) => (settings, None),
                Err(err) => (Settings::default(), Some(err)),
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => (Settings::default(), None),
            Err(err) => (
                Settings::default(),
                Some(format!("settings file could not be read: {err}")),
            ),
        };
        Self {
            path,
            settings,
            note,
        }
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn note(&self) -> Option<&str> {
        self.note.as_deref()
    }

    /// Change the settings and save. On a failed save the change still
    /// applies for this run, and the note says it was not kept.
    pub fn update(&mut self, change: impl FnOnce(&mut Settings)) {
        change(&mut self.settings);
        match save_atomic(&self.path, &self.settings.to_json()) {
            Ok(()) => self.note = None,
            Err(err) => self.note = Some(format!("settings not saved: {err}")),
        }
    }
}

/// Write `text` to `path` through a temp file, so a crash mid-write
/// leaves the old file in place.
pub fn save_atomic(path: &Path, text: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text).map_err(|err| err.to_string())?;
    std::fs::rename(&tmp, path).map_err(|err| {
        let _ = std::fs::remove_file(&tmp);
        err.to_string()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_the_spec() {
        let settings = Settings::default();
        assert!(!settings.auto_update);
        assert!(!settings.first_launch_done);
        assert_eq!(settings.ask_timeout_secs, 60);
        assert!(!settings.save_logs_to_file);
        assert!(settings.copy_invite_on_start);
    }

    #[test]
    fn round_trips_through_json() {
        let settings = Settings {
            auto_update: true,
            first_launch_done: true,
            ask_timeout_secs: 30,
            save_logs_to_file: true,
            copy_invite_on_start: false,
        };
        assert_eq!(Settings::parse(&settings.to_json()), Ok(settings));
    }

    #[test]
    fn bad_fields_fall_back_to_defaults() {
        let parsed = Settings::parse(
            r#"{"auto_update":"yes","ask_timeout_secs":7,"save_logs_to_file":true}"#,
        )
        .expect("json");
        assert!(!parsed.auto_update);
        assert_eq!(parsed.ask_timeout_secs, 60);
        assert!(parsed.save_logs_to_file);
        assert!(parsed.copy_invite_on_start);
    }

    #[test]
    fn not_json_is_an_error() {
        assert!(Settings::parse("{not json").is_err());
    }

    #[test]
    fn ask_timeout_cycles_through_the_choices() {
        assert_eq!(Settings::next_ask_timeout(15), 30);
        assert_eq!(Settings::next_ask_timeout(60), 15);
        assert_eq!(Settings::next_ask_timeout(99), 15);
    }

    #[test]
    fn corrupt_file_gives_defaults_with_a_note() {
        let dir = std::env::temp_dir().join(format!("studioleash-settings-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(dir.join(SETTINGS_FILE), "{broken").expect("write");
        let store = SettingsStore::load(&dir);
        assert_eq!(store.settings(), &Settings::default());
        assert!(store.note().is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn update_saves_and_reloads() {
        let dir =
            std::env::temp_dir().join(format!("studioleash-settings-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut store = SettingsStore::load(&dir);
        store.update(|settings| settings.save_logs_to_file = true);
        let reloaded = SettingsStore::load(&dir);
        assert!(reloaded.settings().save_logs_to_file);
        assert!(reloaded.note().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
