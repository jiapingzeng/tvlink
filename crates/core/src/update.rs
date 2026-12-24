//! Finding new versions and making sure they are genuine.
//!
//! A release is a setup program plus `latest.json`, which names it and carries
//! its hash, and `latest.json.sig`, an Ed25519 signature of that file. The
//! download is checked twice: by the app, and again by the elevated process that
//! runs it, since any program of the user's could change the file in between.

use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use ring::{digest, signature};
use semver::Version;
use serde::{Deserialize, Serialize};

pub const MANIFEST: &str = "latest.json";
pub const SIGNATURE: &str = "latest.json.sig";
const SETUP: &str = "setup.exe";
const MAX_MANIFEST: u64 = 64 * 1024;
const MAX_SETUP: u64 = 300 * 1024 * 1024;

/// Test builds take their channel and folders from the environment and do not
/// ask for administrator rights. Never ship one.
pub const TEST: bool = cfg!(feature = "update-test");

/// This build's version. Nightly builds are given theirs by release\build.ps1.
pub const VERSION: &str = match option_env!("TVLINK_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Track {
    #[default]
    Stable,
    Nightly,
}

/// How often to look for updates.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Every {
    #[default]
    Day,
    Week,
    Never,
}

impl Every {
    pub fn seconds(self) -> Option<u64> {
        match self {
            Self::Day => Some(24 * 60 * 60),
            Self::Week => Some(7 * 24 * 60 * 60),
            Self::Never => None,
        }
    }
}

/// An update, and the track it was published on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Found {
    pub track: Track,
    pub release: Release,
}

/// What one user chose, and what the last check found.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    pub every: Every,
    pub track: Track,
    /// When the last successful check was, in seconds since 1970.
    pub checked: Option<u64>,
    /// Remembered, so that a restart between two checks does not hide it.
    pub found: Option<Found>,
}

impl Preferences {
    /// Anything missing or unreadable counts as the defaults.
    pub fn load(path: &Path) -> Self {
        fs::read_to_string(path).ok().and_then(|text| toml::from_str(&text).ok()).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        fs::create_dir_all(path.parent().context("no folder")?)?;
        Ok(fs::write(path, toml::to_string(self)?)?)
    }

    pub fn due(&self, now: u64) -> bool {
        let Some(every) = self.every.seconds() else { return false };
        // A check in the future means that the clock was wrong.
        self.checked.is_none_or(|last| last > now || now - last >= every)
    }
}

/// Both tracks, and who has to have signed what is on them.
#[derive(Debug, Clone, Deserialize)]
pub struct Source {
    pub stable: String,
    pub nightly: String,
    pub key: String,
}

impl Source {
    /// `None` when this build has no update source.
    pub fn built_in() -> Option<Self> {
        if TEST {
            let var = |name| std::env::var(name).ok();
            let url = var("TVLINK_UPDATE_URL")?;
            let track = |name| format!("{url}/{name}");
            return Some(Self { stable: track("stable"), nightly: track("nightly"), key: var("TVLINK_UPDATE_KEY")? });
        }
        let source: Self = toml::from_str(include_str!("../../../release/channel.toml")).ok()?;
        (!source.stable.is_empty() && !source.key.is_empty()).then_some(source)
    }

    pub fn has_nightly(&self) -> bool {
        !self.nightly.is_empty()
    }

    pub fn channel(&self, track: Track) -> Channel {
        let url = if track == Track::Nightly { &self.nightly } else { &self.stable };
        Channel { url: url.clone(), key: self.key.clone() }
    }

    /// The newest release on `track` that is newer than `current`.
    pub fn check(&self, track: Track, current: &str) -> Result<Option<Found>> {
        let look = |track| -> Result<Option<Found>> {
            let found = self.channel(track).check(current)?;
            if let Some(release) = &found {
                ensure!(
                    track == Track::Nightly || !is_nightly(&release.version),
                    "the stable channel offers a nightly version"
                );
            }
            Ok(found.map(|release| Found { track, release }))
        };
        if track == Track::Stable || !self.has_nightly() {
            return look(Track::Stable);
        }
        // A finished version beats the nightlies that led to it, and nightlies may pause.
        match (look(Track::Nightly), look(Track::Stable)) {
            (Ok(Some(nightly)), Ok(Some(stable))) => {
                Ok(Some(if newer(&stable.release.version, &nightly.release.version) { stable } else { nightly }))
            }
            (Ok(Some(found)), _) | (_, Ok(Some(found))) => Ok(Some(found)),
            (Err(error), _) => Err(error),
            (Ok(None), stable) => stable,
        }
    }
}

/// One place that updates come from.
#[derive(Debug, Clone, Deserialize)]
pub struct Channel {
    pub url: String,
    pub key: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    pub version: String,
    /// The setup's name on the server.
    pub file: String,
    pub size: u64,
    pub sha256: String,
}

impl Channel {
    /// The published release, if it is newer than `current`.
    pub fn check(&self, current: &str) -> Result<Option<Release>> {
        let (manifest, signature) = self.manifest()?;
        let release = self.open(&manifest, &signature)?;
        Ok(newer(&release.version, current).then_some(release))
    }

    /// Fetches `release` into `dir`, replacing what is there. `progress` gets percentages.
    pub fn download(&self, release: &Release, dir: &Path, mut progress: impl FnMut(u8)) -> Result<()> {
        let _ = fs::remove_dir_all(dir);
        fs::create_dir_all(dir)?;
        let (manifest, signature) = self.manifest()?;
        ensure!(self.open(&manifest, &signature)? == *release, "a newer version was just published; check again");
        fs::write(dir.join(MANIFEST), manifest)?;
        fs::write(dir.join(SIGNATURE), signature)?;

        let mut reader = self.get(&release.file, Duration::from_secs(1800))?.into_reader();
        let (mut setup, mut chunk) = (Vec::new(), vec![0; 256 * 1024]);
        loop {
            let read = reader.read(&mut chunk).context("the download was interrupted")?;
            if read == 0 {
                break;
            }
            setup.extend_from_slice(&chunk[..read]);
            ensure!(setup.len() as u64 <= release.size, "the download is larger than announced");
            progress((setup.len() as u64 * 100 / release.size) as u8);
        }
        release.matches(&setup)?;
        fs::write(dir.join(SETUP), setup)?;
        Ok(())
    }

    /// Reads a downloaded release back, trusting nothing in `dir`. Use the
    /// returned bytes; the file may change at any time.
    pub fn verify(&self, dir: &Path) -> Result<(Release, Vec<u8>)> {
        let release = self.open(&read(&dir.join(MANIFEST), MAX_MANIFEST)?, &read(&dir.join(SIGNATURE), MAX_MANIFEST)?)?;
        let setup = read(&dir.join(SETUP), release.size)?;
        release.matches(&setup)?;
        Ok((release, setup))
    }

    fn manifest(&self) -> Result<(Vec<u8>, Vec<u8>)> {
        let fetch = |name| -> Result<Vec<u8>> {
            let mut body = self.get(name, Duration::from_secs(30))?;
            Ok(body.with_config().limit(MAX_MANIFEST).read_to_vec()?)
        };
        Ok((fetch(MANIFEST)?, fetch(SIGNATURE)?))
    }

    fn get(&self, name: &str, limit: Duration) -> Result<ureq::Body> {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            // Redirects must not lead away from HTTPS.
            .https_only(self.url.starts_with("https:"))
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_global(Some(limit))
            .user_agent("tvlink")
            .build()
            .into();
        let url = format!("{}/{name}", self.url.trim_end_matches('/'));
        let response = agent.get(&url).call().context("cannot reach the update server")?;
        Ok(response.into_body())
    }

    fn open(&self, manifest: &[u8], signature: &[u8]) -> Result<Release> {
        let key = from_hex(&self.key).context("the update key is malformed")?;
        let signature = std::str::from_utf8(signature).ok().and_then(from_hex).context("the signature is malformed")?;
        if signature::UnparsedPublicKey::new(&signature::ED25519, key).verify(manifest, &signature).is_err() {
            bail!("the update is not signed by tvlink's publisher");
        }
        let release: Release = serde_json::from_slice(manifest)?;
        ensure!(parse(&release.version).is_some(), "the update has no valid version");
        ensure!((1..=MAX_SETUP).contains(&release.size), "the update has no valid size");
        Ok(release)
    }
}

impl Release {
    fn matches(&self, setup: &[u8]) -> Result<()> {
        ensure!(
            setup.len() as u64 == self.size && self.sha256.eq_ignore_ascii_case(&sha256(setup)),
            "the download is damaged or was changed"
        );
        Ok(())
    }
}

fn read(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let file = fs::File::open(path).with_context(|| format!("reading {}", path.display()))?;
    let mut data = Vec::new();
    file.take(limit + 1).read_to_end(&mut data)?;
    ensure!(data.len() as u64 <= limit, "{} is too large", path.display());
    Ok(data)
}

fn parse(version: &str) -> Option<Version> {
    Version::parse(version).ok()
}

pub fn is_nightly(version: &str) -> bool {
    parse(version).is_some_and(|v| !v.pre.is_empty())
}

/// Whether version `a` comes after `b`. Anything unreadable does not.
pub fn newer(a: &str, b: &str) -> bool {
    matches!((parse(a), parse(b)), (Some(a), Some(b)) if a > b)
}

pub fn sha256(data: &[u8]) -> String {
    to_hex(digest::digest(&digest::SHA256, data).as_ref())
}

pub fn to_hex(data: &[u8]) -> String {
    data.iter().map(|b| format!("{b:02x}")).collect()
}

fn from_hex(text: &str) -> Option<Vec<u8>> {
    let digits: Vec<u8> = text.trim().chars().map(|c| c.to_digit(16).map(|d| d as u8)).collect::<Option<_>>()?;
    digits.len().is_multiple_of(2).then(|| digits.chunks(2).map(|p| p[0] << 4 | p[1]).collect())
}

/// Where setup puts the programs on Windows. Only administrators can write there.
pub fn program_dir() -> PathBuf {
    if TEST && let Some(dir) = std::env::var_os("TVLINK_PROGRAMS") {
        return dir.into();
    }
    let base = std::env::var_os("ProgramFiles").unwrap_or_else(|| r"C:\Program Files".into());
    PathBuf::from(base).join("tvlink")
}
