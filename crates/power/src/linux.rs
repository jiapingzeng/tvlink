//! systemd-logind signals, with a delay lock so the TV can be told in time.

use std::time::Duration;

use anyhow::{Context, Result};
use futures_util::StreamExt;
use zbus::{
    proxy,
    zvariant::{OwnedFd, OwnedValue},
};

use crate::{Handler, PowerEvent};

/// logind's default `InhibitDelayMaxSec` is five seconds.
const LIMIT: Duration = Duration::from_secs(4);

#[proxy(
    interface = "org.freedesktop.login1.Manager",
    default_service = "org.freedesktop.login1",
    default_path = "/org/freedesktop/login1"
)]
trait Manager {
    fn inhibit(&self, what: &str, who: &str, why: &str, mode: &str) -> zbus::Result<OwnedFd>;
    #[zbus(signal)]
    fn prepare_for_sleep(&self, start: bool) -> zbus::Result<()>;
    #[zbus(signal)]
    fn prepare_for_shutdown(&self, start: bool) -> zbus::Result<()>;
    /// systemd 255 and later; carries whether this is a reboot.
    #[zbus(signal)]
    fn prepare_for_shutdown_with_metadata(
        &self,
        start: bool,
        metadata: std::collections::HashMap<String, OwnedValue>,
    ) -> zbus::Result<()>;
}

/// Reports events until the bus connection is lost.
pub fn watch(handler: impl Handler) -> Result<()> {
    zbus::block_on(run(std::sync::Arc::new(handler)))
}

async fn run(handler: std::sync::Arc<dyn Handler>) -> Result<()> {
    let bus = zbus::Connection::system().await.context("connecting to the system bus")?;
    let logind = ManagerProxy::new(&bus).await?;
    let mut sleep = logind.receive_prepare_for_sleep().await?;
    let mut shutdown = logind.receive_prepare_for_shutdown().await?;
    let mut detailed = logind.receive_prepare_for_shutdown_with_metadata().await?;
    let lock = || logind.inhibit("sleep:shutdown", "tvlink", "Turning the TV off", "delay");
    let mut held = Some(lock().await.context("taking a logind delay lock")?);

    let later = |event| {
        let handler = handler.clone();
        std::thread::spawn(move || handler(event, Duration::MAX));
    };
    later(PowerEvent::Start);

    loop {
        // logind sends the detailed signal first, then the plain one.
        futures_util::select_biased! {
            signal = detailed.next() => {
                let signal = signal.context("lost the system bus")?;
                let args = signal.args()?;
                if args.start && held.is_some() {
                    let kind = args.metadata.get("type").and_then(|v| <&str>::try_from(v).ok());
                    let restart = matches!(kind, Some("reboot" | "soft-reboot" | "kexec"));
                    handler(if restart { PowerEvent::Restart } else { PowerEvent::Shutdown }, LIMIT);
                    held = None;
                }
            }
            signal = shutdown.next() => {
                let signal = signal.context("lost the system bus")?;
                if signal.args()?.start && held.take().is_some() {
                    handler(PowerEvent::Shutdown, LIMIT);
                }
            }
            signal = sleep.next() => {
                let signal = signal.context("lost the system bus")?;
                if signal.args()?.start {
                    handler(PowerEvent::Sleep, LIMIT);
                    held = None;
                } else {
                    held = lock().await.ok();
                    later(PowerEvent::Wake);
                }
            }
        }
    }
}
