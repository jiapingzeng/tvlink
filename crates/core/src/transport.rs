//! The seam between "what the user wants" and "how the TV is reached".
//!
//! [`crate::webos::WebOsTransport`] is the only implementation today. A USB-CEC
//! adapter would be a second one that supports power, input and volume but not
//! picture settings; [`Controller`] already falls through to the next transport
//! when one lacks a capability or cannot reach the TV.

use std::{collections::BTreeMap, sync::Arc, time::Duration};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, thiserror::Error)]
pub enum Error {
    #[error("{0} is not supported by this connection")]
    Unsupported(&'static str),
    #[error("the TV is not reachable: {0}")]
    Offline(String),
    #[error("tvlink is not paired with the TV")]
    NotPaired,
    #[error("the TV refused: {0}")]
    Rejected(String),
    #[error("the TV did not answer in time")]
    Timeout,
}

impl Error {
    /// Whether another transport could plausibly do better.
    fn try_next(&self) -> bool {
        !matches!(self, Error::Rejected(_))
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Capability {
    PowerOn,
    PowerOff,
    Screen,
    Input,
    Volume,
    Settings,
    State,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PowerState {
    On,
    /// Powered, panel dark.
    ScreenOff,
    /// Network is up, TV is off.
    Standby,
    /// Not answering: off, or off the network.
    #[default]
    Unreachable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Input {
    /// The TV's own id, such as `HDMI_1`.
    pub id: String,
    pub label: String,
    pub connected: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TvState {
    pub power: PowerState,
    /// Input id when an input is showing, otherwise the running app's id.
    pub input: Option<String>,
    pub inputs: Vec<Input>,
    pub volume: Option<u8>,
    pub muted: Option<bool>,
    /// What the TV reports, by category. It may keep some to itself.
    pub settings: BTreeMap<String, SettingValues>,
}

pub type SettingValues = BTreeMap<String, Value>;

/// One way of reaching a TV. Methods a transport cannot do keep their default.
#[async_trait]
pub trait Transport: Send + Sync {
    fn name(&self) -> &'static str;
    fn supports(&self, capability: Capability) -> bool;

    /// Returns once the TV is confirmed on.
    async fn power_on(&self) -> Result<()> {
        Err(Error::Unsupported("power on"))
    }
    /// With `only_if_input`, leaves the TV alone when it shows something else.
    /// Returns whether the TV ends up off.
    async fn power_off(&self, _only_if_input: Option<&str>) -> Result<bool> {
        Err(Error::Unsupported("power off"))
    }
    async fn set_screen(&self, _on: bool) -> Result<()> {
        Err(Error::Unsupported("screen blanking"))
    }
    async fn set_input(&self, _id: &str) -> Result<()> {
        Err(Error::Unsupported("input switching"))
    }
    async fn set_volume(&self, _volume: u8) -> Result<()> {
        Err(Error::Unsupported("volume"))
    }
    async fn set_mute(&self, _mute: bool) -> Result<()> {
        Err(Error::Unsupported("mute"))
    }
    async fn set_settings(&self, _category: &str, _values: &SettingValues) -> Result<()> {
        Err(Error::Unsupported("TV settings"))
    }
    /// `None` when the TV will not say.
    async fn get_setting(&self, _category: &str, _key: &str) -> Result<Option<Value>> {
        Err(Error::Unsupported("reading settings"))
    }
    async fn state(&self) -> Result<TvState> {
        Err(Error::Unsupported("reading state"))
    }
    /// Keeps any connection warm, so that power-off during shutdown is a single
    /// message and not a fresh handshake.
    async fn keep_alive(&self) -> Result<()> {
        Ok(())
    }
    /// Forgets connections that cannot have survived a sleep.
    async fn reset(&self) {}
}

/// Tries transports in order of preference.
#[derive(Clone, Default)]
pub struct Controller {
    transports: Vec<Arc<dyn Transport>>,
}

macro_rules! first_that_works {
    ($self:ident, $cap:expr, $what:literal, $t:ident => $call:expr) => {{
        let mut last = Error::Unsupported($what);
        for $t in $self.transports.iter().filter(|t| t.supports($cap)) {
            match $call.await {
                Ok(value) => return Ok(value),
                Err(error) => {
                    tracing::debug!(transport = $t.name(), %error, concat!($what, " failed"));
                    let stop = !error.try_next();
                    last = error;
                    if stop {
                        break;
                    }
                }
            }
        }
        Err(last)
    }};
}

impl Controller {
    pub fn new(transports: Vec<Arc<dyn Transport>>) -> Self {
        Self { transports }
    }

    pub async fn power_on(&self) -> Result<()> {
        first_that_works!(self, Capability::PowerOn, "power on", t => t.power_on())
    }
    pub async fn power_off(&self, only_if_input: Option<&str>) -> Result<bool> {
        first_that_works!(self, Capability::PowerOff, "power off", t => t.power_off(only_if_input))
    }
    pub async fn set_screen(&self, on: bool) -> Result<()> {
        first_that_works!(self, Capability::Screen, "screen blanking", t => t.set_screen(on))
    }
    pub async fn set_input(&self, id: &str) -> Result<()> {
        first_that_works!(self, Capability::Input, "input switching", t => t.set_input(id))
    }
    pub async fn set_volume(&self, volume: u8) -> Result<()> {
        first_that_works!(self, Capability::Volume, "volume", t => t.set_volume(volume))
    }
    pub async fn set_mute(&self, mute: bool) -> Result<()> {
        first_that_works!(self, Capability::Volume, "mute", t => t.set_mute(mute))
    }
    pub async fn set_settings(&self, category: &str, values: &SettingValues) -> Result<()> {
        first_that_works!(self, Capability::Settings, "TV settings", t => t.set_settings(category, values))
    }
    pub async fn get_setting(&self, category: &str, key: &str) -> Result<Option<Value>> {
        first_that_works!(self, Capability::Settings, "reading settings", t => t.get_setting(category, key))
    }
    pub async fn state(&self) -> Result<TvState> {
        first_that_works!(self, Capability::State, "reading state", t => t.state())
    }
    pub async fn keep_alive(&self) -> Result<()> {
        let mut result = Ok(());
        for t in &self.transports {
            result = result.and(t.keep_alive().await);
        }
        result
    }
    pub async fn reset(&self) {
        for t in &self.transports {
            t.reset().await;
        }
    }
}

pub(crate) async fn within<T>(limit: Duration, f: impl Future<Output = Result<T>>) -> Result<T> {
    tokio::time::timeout(limit, f).await.unwrap_or(Err(Error::Timeout))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// Stands in for the future USB-CEC adapter: power only.
    #[derive(Default)]
    struct Cec(AtomicU32);
    #[async_trait]
    impl Transport for Cec {
        fn name(&self) -> &'static str {
            "cec"
        }
        fn supports(&self, c: Capability) -> bool {
            matches!(c, Capability::PowerOn | Capability::PowerOff)
        }
        async fn power_on(&self) -> Result<()> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    struct Network(Error);
    #[async_trait]
    impl Transport for Network {
        fn name(&self) -> &'static str {
            "network"
        }
        fn supports(&self, _: Capability) -> bool {
            true
        }
        async fn power_on(&self) -> Result<()> {
            Err(self.0.clone())
        }
    }

    #[tokio::test]
    async fn falls_through_to_the_next_transport() {
        let cec = Arc::new(Cec::default());
        let c = Controller::new(vec![Arc::new(Network(Error::Offline("x".into()))), cec.clone()]);
        c.power_on().await.unwrap();
        assert_eq!(cec.0.load(Ordering::SeqCst), 1);
        assert!(matches!(c.set_volume(3).await, Err(Error::Unsupported(_))));
    }

    #[tokio::test]
    async fn a_refusal_is_final() {
        let cec = Arc::new(Cec::default());
        let c = Controller::new(vec![Arc::new(Network(Error::Rejected("no".into()))), cec.clone()]);
        assert!(matches!(c.power_on().await, Err(Error::Rejected(_))));
        assert_eq!(cec.0.load(Ordering::SeqCst), 0);
    }
}
