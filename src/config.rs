use crate::error::{At, Error, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    #[default]
    Russian,
    English,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    #[default]
    Dark,
    Light,
    System,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub schema: u32,
    pub language: Language,
    pub theme: Theme,
    pub installation: Option<PathBuf>,
    pub download_directory: Option<PathBuf>,
    pub selected: Option<String>,
    pub favorites: BTreeSet<String>,
    pub activations: BTreeMap<String, u64>,
    pub restore_strategy: bool,
    pub autostart: bool,
    pub start_minimized: bool,
    pub close_to_tray: bool,
    pub stop_on_exit: bool,
    pub restore_window: bool,
    pub window: Option<(i32, i32, u32, u32)>,
    pub auto_check: bool,
    pub check_hours: u32,
    pub prereleases: bool,
    pub notifications: bool,
    pub backup_retention: usize,
    pub log_retention: usize,
    pub log_level: String,
    pub monitor_seconds: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            schema: 1,
            language: Language::Russian,
            theme: Theme::Dark,
            installation: None,
            download_directory: None,
            selected: None,
            favorites: BTreeSet::new(),
            activations: BTreeMap::new(),
            restore_strategy: true,
            autostart: false,
            start_minimized: false,
            close_to_tray: true,
            stop_on_exit: false,
            restore_window: true,
            window: None,
            auto_check: true,
            check_hours: 12,
            prereleases: false,
            notifications: true,
            backup_retention: 3,
            log_retention: 7,
            log_level: "INFO".into(),
            monitor_seconds: 4,
        }
    }
}

impl Settings {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        // Files predating the schema used the same field names.
        let mut settings: Self = serde_json::from_slice(bytes)?;
        if settings.schema > 1 {
            return Err(Error::invalid("Unsupported configuration schema"));
        }
        settings.schema = 1;
        if settings
            .installation
            .iter()
            .chain(settings.download_directory.iter())
            .any(|path| !path.is_absolute())
            || !(1..=168).contains(&settings.check_hours)
            || !(1..=12).contains(&settings.backup_retention)
            || !(1..=30).contains(&settings.log_retention)
            || !(2..=120).contains(&settings.monitor_seconds)
            || !["TRACE", "DEBUG", "INFO", "WARN", "ERROR"].contains(&settings.log_level.as_str())
        {
            return Err(Error::invalid("Invalid setting value"));
        }
        Ok(settings)
    }
}

pub struct Storage {
    pub root: PathBuf,
}

impl Storage {
    pub fn prepare(root: PathBuf) -> Result<Self> {
        for folder in ["config", "cache", "logs", "backups", "staging"] {
            let path = root.join(folder);
            fs::create_dir_all(&path).at("Create application directory", &path)?;
        }
        Ok(Self { root })
    }

    fn settings_path(&self) -> PathBuf {
        self.root.join("config/settings.json")
    }

    pub fn load(&self) -> Result<(Settings, Option<String>)> {
        let path = self.settings_path();
        if !path.try_exists().at("Locate settings", &path)? {
            return Ok((Settings::default(), None));
        }
        let bytes = read_bounded(&path, 512 * 1024)?;
        match Settings::parse(&bytes) {
            Ok(settings) => Ok((settings, None)),
            Err(error) => {
                let mut backup = tempfile::Builder::new()
                    .prefix("settings-invalid-")
                    .suffix(".json")
                    .tempfile_in(
                        path.parent()
                            .ok_or_else(|| Error::invalid("Settings parent missing"))?,
                    )?;
                backup.write_all(&bytes)?;
                let (_, saved) = backup.keep().map_err(|error| error.error)?;
                Ok((
                    Settings::default(),
                    Some(format!("{error}\n{}", saved.display())),
                ))
            }
        }
    }

    pub fn save(&self, settings: &Settings) -> Result<()> {
        atomic_write(&self.settings_path(), &serde_json::to_vec_pretty(settings)?)
    }

    pub fn engine(&self, settings: &Settings) -> PathBuf {
        settings
            .installation
            .clone()
            .unwrap_or_else(|| self.root.join("engine"))
    }
}

pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| Error::invalid("File has no parent directory"))?;
    let mut temporary =
        tempfile::NamedTempFile::new_in(parent).at("Create temporary file", parent)?;
    temporary
        .write_all(bytes)
        .at("Write temporary file", path)?;
    temporary
        .as_file()
        .sync_all()
        .at("Flush temporary file", path)?;
    temporary
        .persist(path)
        .map_err(|error| error.error)
        .at("Replace file", path)?;
    Ok(())
}

pub fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    fs::File::open(path)
        .at("Open file", path)?
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .at("Read file", path)?;
    if bytes.len() as u64 > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "File size exceeds the limit",
        ))
        .at("Read file", path);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_settings_and_keeps_unknown_schemas_out() {
        let migrated = Settings::parse(br#"{"schema":0,"language":"english"}"#).unwrap();
        assert_eq!(migrated.schema, 1);
        assert_eq!(migrated.language, Language::English);
        assert!(migrated.restore_strategy);
        assert!(Settings::parse(br#"{"schema":9}"#).is_err());
    }

    #[test]
    fn replaces_settings_and_preserves_a_corrupt_copy() {
        let directory = tempfile::tempdir().unwrap();
        let storage = Storage::prepare(directory.path().to_owned()).unwrap();
        let settings = Settings {
            notifications: false,
            ..Default::default()
        };
        storage.save(&Settings::default()).unwrap();
        storage.save(&settings).unwrap();
        assert!(!storage.load().unwrap().0.notifications);
        fs::write(storage.settings_path(), b"broken json").unwrap();
        let (defaults, warning) = storage.load().unwrap();
        assert!(defaults.notifications && warning.is_some());
        assert_eq!(
            fs::read_dir(directory.path().join("config"))
                .unwrap()
                .count(),
            2
        );
    }
}
