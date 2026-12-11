//! What a settings file that does not read means (decision D156): one thing everywhere. A file
//! that is not there is the defaults; one that is there and cannot be read, is not JSON, or holds
//! what is no setting is a `SettingsError`, never the defaults (decision D135). A process that
//! must go on reads through `KeptSettings`, the one keep-going rule: it says why once, and goes
//! on with the last settings that read, or the defaults where none has.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::Value;

use super::{Paths, Settings};

/// Which settings file did not read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsFile {
    /// The user's own, `~/.nypi/settings.json`.
    Own,
    /// A trusted project's `.nypi/settings.json`.
    Project,
}

/// Why the settings did not read. The words name no path of this machine and nothing of the
/// file's content (a value may be one the user would not show), so the board may show them as
/// they are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingsError {
    /// The file is there and could not be read: permissions, a folder in its place, the disk.
    Unreadable { file: SettingsFile, kind: std::io::ErrorKind },
    /// Not JSON (text that is not UTF-8 included), at this line and column.
    NotJson { file: SettingsFile, line: usize, column: usize },
    /// JSON, and not settings: a value of the wrong kind, under `section` when one can be named.
    NotSettings { section: Option<String> },
}

impl std::fmt::Display for SettingsFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            SettingsFile::Own => "settings.json",
            SettingsFile::Project => "the project's .nypi/settings.json",
        })
    }
}

impl std::fmt::Display for SettingsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SettingsError::Unreadable { file, kind } => write!(f, "{file} could not be read: {kind}"),
            SettingsError::NotJson { file, line, column } => {
                write!(f, "{file} is not JSON at line {line}, column {column}")
            }
            SettingsError::NotSettings { section: None } => {
                f.write_str("settings.json holds a value NyPi cannot read as a setting")
            }
            SettingsError::NotSettings { section: Some(section) } => {
                write!(f, "settings.json holds a value NyPi cannot read as a setting, under `{section}`")
            }
        }
    }
}

impl std::error::Error for SettingsError {}

/// The JSON of the file at `path`; None only when there is no file.
pub(super) fn read_settings_file(path: &Path, file: SettingsFile) -> Result<Option<Value>, SettingsError> {
    match std::fs::read(path) {
        Ok(bytes) => settings_json(&bytes, file).map(Some),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(SettingsError::Unreadable { file, kind: error.kind() }),
    }
}

/// `bytes` as JSON, read whole, so text that is not UTF-8 is not JSON either.
pub(crate) fn settings_json(bytes: &[u8], file: SettingsFile) -> Result<Value, SettingsError> {
    serde_json::from_slice(bytes).map_err(|error| SettingsError::NotJson {
        file,
        line: error.line(),
        column: error.column(),
    })
}

/// `merged` as settings; when it is not, the first top-level section that alone does not read
/// over the defaults is named. serde's own words are left out: they quote the value.
pub(super) fn settings_of(merged: Value, defaults: &Value) -> Result<Settings, SettingsError> {
    match serde_json::from_value::<Settings>(merged.clone()) {
        Ok(settings) => Ok(settings),
        Err(_) => {
            let section = merged.as_object().and_then(|sections| {
                sections.iter().find_map(|(key, value)| {
                    let mut alone = defaults.clone();
                    alone[key.as_str()] = value.clone();
                    serde_json::from_value::<Settings>(alone).is_err().then(|| key.clone())
                })
            });
            Err(SettingsError::NotSettings { section })
        }
    }
}

/// The one way a process that must go on reads its settings (decision D156): the hub's services,
/// the supervisor, a node, a command whose work must not stop at a stray comma. Read again at
/// each `now`; when the files do not read, the last settings that did (the defaults when none has
/// here), and why, said once for each new reason. What holds one keeps it as long as it runs, so
/// a broken file never quietly drops what the last good read had (the user's notice channels
/// first). Settings about safety stay read once, by what reads them once.
pub struct KeptSettings {
    paths: Paths,
    cwd: PathBuf,
    kept: Mutex<Kept>,
}

#[derive(Default)]
struct Kept {
    last: Option<Settings>,
    said: Option<SettingsError>,
}

impl KeptSettings {
    /// The settings at `cwd`, a trusted project's included.
    pub fn new(paths: &Paths, cwd: &Path) -> KeptSettings {
        KeptSettings { paths: paths.clone(), cwd: cwd.to_path_buf(), kept: Mutex::default() }
    }

    /// The user's own settings on this machine, never a project's.
    pub fn home(paths: &Paths) -> KeptSettings {
        KeptSettings::new(paths, &paths.home)
    }

    /// The settings as the files say now, or what this goes on with when they do not read; `say`
    /// hears why, in one sentence, the first time for each reason.
    pub fn now(&self, say: impl FnOnce(&str)) -> Settings {
        let read = Settings::load(&self.paths, &self.cwd);
        let mut kept = self.kept.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        match read {
            Ok(settings) => {
                kept.last = Some(settings.clone());
                kept.said = None;
                settings
            }
            Err(error) => {
                if kept.said.as_ref() != Some(&error) {
                    let with = if kept.last.is_some() { "the settings last read" } else { "the defaults" };
                    say(&format!("{error}; going on with {with}"));
                    kept.said = Some(error);
                }
                kept.last.clone().unwrap_or_default()
            }
        }
    }
}
