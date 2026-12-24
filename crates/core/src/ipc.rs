//! Local requests from the window and the command line to the daemon.
//!
//! One JSON line each way per connection, over a named pipe on Windows and a
//! Unix socket elsewhere.

use std::{collections::BTreeMap, io::{self, BufRead, BufReader, Read, Write}, sync::Arc};

use anyhow::{Context, Result, bail};
use interprocess::local_socket::{
    ListenerOptions, Name, prelude::*, tokio::Listener as AsyncListener,
    tokio::Stream as AsyncStream, traits::tokio::Listener as _,
};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};

use crate::{
    config::Automation,
    discovery::Found,
    engine::Engine,
    transport::{SettingValues, TvState},
};

const MAX_LINE: u64 = 64 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Request {
    Status,
    Discover,
    Pair { host: String },
    Forget,
    PowerOn,
    PowerOff,
    Screen { on: bool },
    /// With `keep`, a change that could hide the screen needs no confirmation.
    SetInput { id: String, keep: bool },
    SetVolume { volume: u8 },
    SetMute { mute: bool },
    SetSettings { category: String, values: SettingValues, keep: bool },
    /// Confirms the changes that are waiting to be undone.
    Keep,
    /// Undoes them now.
    Undo,
    SetMacs { macs: Vec<String> },
    SetAutomation(Automation),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Response {
    Done,
    Status(Box<Status>),
    Discovered(Vec<Found>),
    Error(String),
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
// An older service leaves out what it does not know, so that it can be updated.
#[serde(default)]
pub struct Status {
    pub version: String,
    /// Last values set here, for settings missing from `state`.
    pub remembered: BTreeMap<String, SettingValues>,
    pub tv: Option<TvInfo>,
    /// The TV no longer accepts our key.
    pub needs_pairing: bool,
    /// Something slow in progress, such as "Turning on".
    pub activity: Option<String>,
    /// Seconds until unconfirmed changes are undone.
    pub undo_in: Option<u64>,
    pub state: TvState,
    pub automation: Automation,
}

/// What clients may know about the TV; the pairing key is not part of it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TvInfo {
    pub name: String,
    pub host: String,
    pub macs: Vec<String>,
}

#[cfg(windows)]
fn name() -> io::Result<Name<'static>> {
    use interprocess::local_socket::GenericNamespaced;
    std::env::var("TVLINK_SOCKET").unwrap_or_else(|_| "tvlink".into()).to_ns_name::<GenericNamespaced>()
}

#[cfg(unix)]
fn path() -> std::path::PathBuf {
    let default = if cfg!(target_os = "macos") { "/var/run/tvlink.sock" } else { "/run/tvlink.sock" };
    std::env::var_os("TVLINK_SOCKET").unwrap_or_else(|| default.into()).into()
}

#[cfg(unix)]
fn name() -> io::Result<Name<'static>> {
    use interprocess::local_socket::GenericFilePath;
    path().into_os_string().to_fs_name::<GenericFilePath>()
}

fn listen() -> Result<AsyncListener> {
    let options = ListenerOptions::new().name(name()?);
    #[cfg(windows)]
    let options = {
        use interprocess::os::windows::{
            local_socket::ListenerOptionsExt, security_descriptor::SecurityDescriptor,
        };
        // Full control for the system, administrators, the service account and
        // whoever started the daemon. Logged-on users may talk to it, but lack
        // the "create instance" right (0x4) needed to impersonate the server.
        let sddl = widestring::u16cstr!(
            "D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;LS)(A;;GA;;;OW)(A;;0x12019b;;;IU)"
        );
        options.security_descriptor(SecurityDescriptor::deserialize(sddl)?)
    };
    #[cfg(unix)]
    let options = options.try_overwrite(true);
    let listener = options.create_tokio().context("another tvlinkd seems to be running")?;
    #[cfg(unix)]
    std::fs::set_permissions(path(), std::os::unix::fs::PermissionsExt::from_mode(0o666))?;
    Ok(listener)
}

/// Serves clients until the listener fails.
pub async fn serve(engine: Arc<Engine>) -> Result<()> {
    let listener = listen()?;
    loop {
        match listener.accept().await {
            Ok(stream) => {
                let engine = engine.clone();
                tokio::spawn(async move {
                    if let Err(error) = answer(stream, &engine).await {
                        tracing::debug!(%error, "client went away");
                    }
                });
            }
            Err(error) => {
                tracing::warn!(%error, "accept failed");
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
        }
    }
}

async fn answer(stream: AsyncStream, engine: &Arc<Engine>) -> Result<()> {
    let mut line = String::new();
    tokio::io::BufReader::new((&stream).take(MAX_LINE)).read_line(&mut line).await?;
    let response = match serde_json::from_str::<Request>(&line) {
        Ok(request) => engine.handle(request).await,
        Err(e) => Response::Error(format!("bad request: {e}")),
    };
    let mut text = serde_json::to_string(&response)?;
    text.push('\n');
    (&stream).write_all(text.as_bytes()).await?;
    // Closing a pipe discards unread data, so wait for the client to hang up.
    let _ = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        (&stream).read(&mut [0; 1]),
    )
    .await;
    Ok(())
}

/// Whether an error from [`call`] means the daemon is not running.
#[derive(Debug, thiserror::Error)]
#[error("the tvlink service is not running")]
pub struct NotRunning;

/// Sends one request and blocks until it is finished. Turning on and pairing
/// can take a minute.
pub fn call(request: &Request) -> Result<Response> {
    let stream = LocalSocketStream::connect(name()?).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => anyhow::Error::new(NotRunning),
        _ => anyhow::Error::new(e).context("cannot reach the tvlink service"),
    })?;
    let mut text = serde_json::to_string(request)?;
    text.push('\n');
    (&stream).write_all(text.as_bytes())?;
    let mut line = String::new();
    BufReader::new((&stream).take(MAX_LINE)).read_line(&mut line)?;
    match serde_json::from_str(&line).context("the tvlink service hung up")? {
        Response::Error(message) => bail!(message),
        response => Ok(response),
    }
}
