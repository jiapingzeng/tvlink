//! On-disk settings, owned by the daemon.

use std::{collections::BTreeMap, fs, io, path::{Path, PathBuf}};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::transport::SettingValues;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub automation: Automation,
    pub tv: Option<Tv>,
    /// How to undo changes nobody has confirmed yet. Kept on disk, since someone
    /// facing a black screen may well reset the PC.
    pub undo: Option<Undo>,
    /// What we last set, for settings the TV does not report.
    pub remembered: BTreeMap<String, SettingValues>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Undo {
    pub input: Option<String>,
    pub settings: BTreeMap<String, SettingValues>,
}

impl Undo {
    pub fn is_empty(&self) -> bool {
        self.input.is_none() && self.settings.values().all(BTreeMap::is_empty)
    }
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tv {
    pub name: String,
    pub host: String,
    /// Wired and wireless addresses; a wake packet goes to each.
    pub macs: Vec<String>,
    /// Lets anyone holding it control the TV, so it never leaves the daemon.
    pub client_key: Option<String>,
    /// Whether the TV spoke TLS when it was paired.
    pub secure: bool,
    /// Overrides the standard ports (3001 with TLS, 3000 without).
    pub port: Option<u16>,
}

impl std::fmt::Debug for Tv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tv")
            .field("name", &self.name)
            .field("host", &self.host)
            .field("macs", &self.macs)
            .field("paired", &self.client_key.is_some())
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Automation {
    pub on_at_start: bool,
    pub on_at_wake: bool,
    pub off_at_shutdown: bool,
    pub off_at_sleep: bool,
    pub off_at_restart: bool,
    /// Off while the PC is used from another device.
    pub off_while_remote: bool,
    /// Blank the panel while the OS has the display switched off.
    pub blank_with_display: bool,
    /// The input this PC is plugged into, such as `HDMI_1`.
    pub pc_input: Option<String>,
    /// Leave the TV on if someone is watching a different input.
    pub only_if_pc_input: bool,
    /// Switch to `pc_input` after turning the TV on.
    pub select_pc_input: bool,
}

impl Default for Automation {
    fn default() -> Self {
        Self {
            on_at_start: true,
            on_at_wake: true,
            off_at_shutdown: true,
            off_at_sleep: true,
            off_at_restart: false,
            off_while_remote: false,
            blank_with_display: false,
            pc_input: None,
            only_if_pc_input: true,
            select_pc_input: false,
        }
    }
}

/// `TVLINK_DIR` overrides the location, for development and tests.
pub fn dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("TVLINK_DIR") {
        return dir.into();
    }
    #[cfg(windows)]
    {
        let base = std::env::var_os("ProgramData").unwrap_or_else(|| r"C:\ProgramData".into());
        PathBuf::from(base).join("tvlink")
    }
    #[cfg(target_os = "macos")]
    {
        "/Library/Application Support/tvlink".into()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        "/var/lib/tvlink".into()
    }
}

impl Config {
    /// A missing file is a fresh install; a broken one is an error, so that a
    /// typo never silently discards the pairing.
    pub fn load(path: &Path) -> Result<Self> {
        match fs::read_to_string(path) {
            Ok(text) => toml::from_str(&text).with_context(|| format!("reading {}", path.display())),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("tmp");
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&tmp).with_context(|| format!("writing {}", tmp.display()))?;
        io::Write::write_all(&mut file, toml::to_string_pretty(self)?.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path).with_context(|| format!("writing {}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/config.toml");
        assert_eq!(Config::load(&path).unwrap(), Config::default());
        let config = Config {
            tv: Some(Tv { host: "10.0.0.2".into(), client_key: Some("k".into()), ..Tv::default() }),
            ..Config::default()
        };
        config.save(&path).unwrap();
        config.save(&path).unwrap();
        assert_eq!(Config::load(&path).unwrap(), config);
    }

    #[test]
    fn broken_file_is_an_error_and_partial_file_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "automation = 3").unwrap();
        assert!(Config::load(&path).is_err());
        fs::write(&path, "[automation]\noff_at_sleep = false").unwrap();
        let c = Config::load(&path).unwrap();
        assert!(!c.automation.off_at_sleep && c.automation.on_at_wake);
    }

    #[test]
    fn debug_hides_the_key() {
        let tv = Tv { client_key: Some("s3cret".into()), ..Tv::default() };
        assert!(!format!("{tv:?}").contains("s3cret"));
    }
}
