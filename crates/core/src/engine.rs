//! Turns client requests and power events into TV commands.

use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::Result;
use tvlink_power::PowerEvent;
use tokio::{
    sync::{Mutex, RwLock},
    task::AbortHandle,
    time::{Instant, sleep, sleep_until},
};

use crate::{
    config::{Automation, Config, Tv},
    discovery, settings,
    ipc::{Request, Response, Status, TvInfo},
    transport::{Controller, Error, PowerState, SettingValues, TvState, within},
    webos::{self, WebOsTransport},
    wol,
};

/// Time to confirm a change that could hide the screen.
pub const CONFIRM: Duration = Duration::from_secs(15);

struct Live {
    config: Config,
    controller: Controller,
}

pub struct Engine {
    path: PathBuf,
    live: RwLock<Live>,
    activity: StdMutex<Option<&'static str>>,
    needs_pairing: AtomicBool,
    /// Whether we blanked the panel, so that we only unblank our own doing.
    blanked: AtomicBool,
    /// Whether the TV was showing the PC when the OS switched the display off. Without
    /// a signal it turns itself off after a while, and should then come back.
    lost_signal: AtomicBool,
    /// Whether the PC is being used from another device.
    remote: AtomicBool,
    /// Whether the TV is only off because of that, and should come back afterwards.
    off_for_remote: AtomicBool,
    /// Stops the background reconnects while the PC is going down.
    going_down: AtomicBool,
    waking: StdMutex<Option<AbortHandle>>,
    /// Held while a guarded change is made, kept or undone.
    changing: Mutex<()>,
    countdown: StdMutex<Option<Countdown>>,
}

struct Countdown {
    until: Instant,
    task: AbortHandle,
}

enum Change {
    Input(String),
    Settings(String, SettingValues),
}

fn controller(tv: Option<&Tv>) -> Controller {
    // A USB-CEC transport would be added to this list.
    Controller::new(tv.map(|tv| Arc::new(WebOsTransport::new(tv.clone())) as _).into_iter().collect())
}

/// Clears the activity text however the operation ends, abort included.
struct Activity<'a>(&'a Engine);
impl Drop for Activity<'_> {
    fn drop(&mut self) {
        *self.0.activity.lock().unwrap() = None;
    }
}

impl Engine {
    pub fn new(path: PathBuf) -> Result<Arc<Self>> {
        let config = Config::load(&path)?;
        Ok(Arc::new(Self {
            path,
            live: RwLock::new(Live { controller: controller(config.tv.as_ref()), config }),
            activity: StdMutex::default(),
            needs_pairing: AtomicBool::new(false),
            blanked: AtomicBool::new(false),
            lost_signal: AtomicBool::new(false),
            remote: AtomicBool::new(false),
            off_for_remote: AtomicBool::new(false),
            going_down: AtomicBool::new(false),
            waking: StdMutex::default(),
            changing: Mutex::default(),
            countdown: StdMutex::default(),
        }))
    }

    /// Holds the connection open while the TV is on.
    pub async fn keep_connected(self: &Arc<Self>) {
        if self.live.read().await.config.undo.is_some() {
            tracing::info!("undoing changes that were never confirmed");
            self.count_down(Duration::ZERO);
        }
        loop {
            if !self.going_down.load(Ordering::SeqCst) {
                let c = self.controller().await;
                let result = c.keep_alive().await;
                self.note(&result);
            }
            sleep(Duration::from_secs(5)).await;
        }
    }

    async fn controller(&self) -> Controller {
        self.live.read().await.controller.clone()
    }

    fn begin(&self, what: &'static str) -> Activity<'_> {
        *self.activity.lock().unwrap() = Some(what);
        Activity(self)
    }

    fn note<T>(&self, result: &Result<T, Error>) {
        match result {
            Ok(_) => self.needs_pairing.store(false, Ordering::SeqCst),
            Err(Error::NotPaired) => self.needs_pairing.store(true, Ordering::SeqCst),
            Err(_) => {}
        }
    }

    async fn update(&self, change: impl FnOnce(&mut Config)) -> Result<()> {
        let mut live = self.live.write().await;
        let mut config = live.config.clone();
        change(&mut config);
        config.save(&self.path)?;
        if config.tv != live.config.tv {
            live.controller = controller(config.tv.as_ref());
        }
        live.config = config;
        Ok(())
    }

    fn cancel_wake(&self) {
        if let Some(task) = self.waking.lock().unwrap().take() {
            task.abort();
        }
    }

    /// Turns the TV on in a task of its own, so that a power-off can cancel it.
    async fn wake(self: &Arc<Self>, automatic: bool) -> Result<(), Error> {
        self.cancel_wake();
        let engine = self.clone();
        let task = tokio::spawn(async move {
            let _activity = engine.begin("Turning on");
            let (c, automation) = {
                let live = engine.live.read().await;
                (live.controller.clone(), live.config.automation.clone())
            };
            let result = c.power_on().await;
            engine.note(&result);
            result?;
            if let (true, true, Some(input)) =
                (automatic, automation.select_pc_input, &automation.pc_input)
            {
                c.set_input(input).await?;
            }
            Ok(())
        });
        *self.waking.lock().unwrap() = Some(task.abort_handle());
        task.await.unwrap_or_else(|_| Err(Error::Rejected("cancelled by a power-off".into())))
    }

    /// Reacts to the PC. For `Sleep`, `Shutdown` and `Restart` the OS waits for
    /// this to return, but only for a moment, so those are kept under `limit`.
    pub async fn on_power(self: &Arc<Self>, event: PowerEvent, limit: Duration) {
        let (automation, c) = {
            let live = self.live.read().await;
            if live.config.tv.is_none() {
                return;
            }
            (live.config.automation.clone(), live.controller.clone())
        };
        tracing::info!(?event, "power event");
        let result = match event {
            PowerEvent::Start | PowerEvent::Wake => {
                self.going_down.store(false, Ordering::SeqCst);
                c.reset().await;
                let wanted =
                    if event == PowerEvent::Start { automation.on_at_start } else { automation.on_at_wake };
                if wanted { self.wake_unless_remote(&automation, true).await } else { Ok(()) }
            }
            PowerEvent::Sleep | PowerEvent::Shutdown | PowerEvent::Restart => {
                self.cancel_wake();
                self.going_down.store(true, Ordering::SeqCst);
                // From here on, waking decides.
                self.off_for_remote.store(false, Ordering::SeqCst);
                self.lost_signal.store(false, Ordering::SeqCst);
                let wanted = match event {
                    PowerEvent::Sleep => automation.off_at_sleep,
                    PowerEvent::Shutdown => automation.off_at_shutdown,
                    _ => automation.off_at_restart,
                };
                if wanted {
                    within(limit, c.power_off(guard(&automation))).await.map(drop)
                } else {
                    Ok(())
                }
            }
            PowerEvent::RemoteStart => {
                self.remote.store(true, Ordering::SeqCst);
                if automation.off_while_remote { self.leave_to_remote(&c, &automation).await } else { Ok(()) }
            }
            PowerEvent::RemoteEnd => {
                self.remote.store(false, Ordering::SeqCst);
                let ours = self.off_for_remote.swap(false, Ordering::SeqCst);
                if ours && !self.going_down.load(Ordering::SeqCst) { self.wake(true).await } else { Ok(()) }
            }
            PowerEvent::DisplayOff => {
                let showing = automation.on_at_wake && self.shows_pc(&c, &automation).await;
                // The PC may have gone to sleep in the meantime.
                let showing = showing && !self.going_down.load(Ordering::SeqCst);
                self.lost_signal.store(showing, Ordering::SeqCst);
                if automation.blank_with_display {
                    let result = self.blank(&c, &automation).await;
                    if result.is_ok() {
                        self.blanked.store(true, Ordering::SeqCst);
                    }
                    result
                } else {
                    Ok(())
                }
            }
            PowerEvent::DisplayOn => {
                let blanked = self.blanked.swap(false, Ordering::SeqCst);
                let lost_signal = self.lost_signal.swap(false, Ordering::SeqCst);
                if lost_signal && automation.on_at_wake {
                    let state = within(Duration::from_millis(1500), c.state()).await;
                    let on = state.is_ok_and(|s| matches!(s.power, PowerState::On | PowerState::ScreenOff));
                    // Also for a TV that is on, since it may be about to turn off. One that
                    // stayed on keeps the input it shows.
                    self.wake_unless_remote(&automation, !on).await
                } else if blanked {
                    c.set_screen(true).await
                } else {
                    Ok(())
                }
            }
        };
        match result {
            Ok(()) => tracing::info!(?event, "done"),
            Err(error) => tracing::warn!(?event, %error, "TV not updated"),
        }
    }

    /// Turns the TV on, or leaves that for when the PC is no longer used from another device.
    async fn wake_unless_remote(self: &Arc<Self>, automation: &Automation, select_input: bool) -> Result<(), Error> {
        if automation.off_while_remote && self.remote.load(Ordering::SeqCst) {
            self.off_for_remote.store(true, Ordering::SeqCst);
            return Ok(());
        }
        self.wake(select_input).await
    }

    async fn shows_pc(&self, c: &Controller, automation: &Automation) -> bool {
        c.state().await.is_ok_and(|state| {
            state.power == PowerState::On && guard(automation).is_none_or(|wanted| state.input.as_deref() == Some(wanted))
        })
    }

    /// Turns the TV off for as long as the PC is used from another device.
    async fn leave_to_remote(&self, c: &Controller, automation: &Automation) -> Result<(), Error> {
        // Connecting may be what woke the PC. A TV that is still starting would miss the command.
        let waking = || self.waking.lock().unwrap().as_ref().is_some_and(|task| !task.is_finished());
        while waking() {
            sleep(Duration::from_millis(100)).await;
        }
        if self.going_down.load(Ordering::SeqCst) || !self.remote.load(Ordering::SeqCst) {
            return Ok(());
        }
        // One that is off already should stay off afterwards.
        if c.state().await?.power != PowerState::Standby && c.power_off(guard(automation)).await? {
            self.off_for_remote.store(true, Ordering::SeqCst);
        }
        Ok(())
    }

    async fn blank(&self, c: &Controller, automation: &Automation) -> Result<(), Error> {
        if let Some(wanted) = guard(automation) {
            let state = c.state().await?;
            if state.power != PowerState::On || state.input.as_deref() != Some(wanted) {
                return Err(Error::Rejected("the TV is showing something else".into()));
            }
        }
        c.set_screen(false).await
    }

    pub async fn handle(self: &Arc<Self>, request: Request) -> Response {
        match self.try_handle(request).await {
            Ok(response) => response,
            Err(e) => Response::Error(format!("{e:#}")),
        }
    }

    async fn try_handle(self: &Arc<Self>, request: Request) -> Result<Response> {
        let needs_tv = !matches!(
            request,
            Request::Status | Request::Discover | Request::Pair { .. } | Request::Forget | Request::SetAutomation(_)
        );
        anyhow::ensure!(!needs_tv || self.live.read().await.config.tv.is_some(), "no TV is paired yet");
        let c = self.controller().await;
        match request {
            Request::Status => return Ok(Response::Status(Box::new(self.status().await))),
            Request::Discover => {
                let found = discovery::discover(Duration::from_secs(3)).await;
                return Ok(Response::Discovered(found));
            }
            Request::Pair { host } => {
                let _activity = self.begin("Waiting for you to accept on the TV");
                let (host, port) = split_port(host.trim());
                anyhow::ensure!(!host.is_empty(), "enter the TV's address");
                let tv = webos::pair(host, port).await?;
                self.update(|config| {
                    if config.tv.as_ref().is_none_or(|old| old.host != tv.host) {
                        config.remembered.clear();
                    }
                    (config.tv, config.undo) = (Some(tv), None);
                }).await?;
                self.needs_pairing.store(false, Ordering::SeqCst);
            }
            Request::Forget => {
                self.cancel_wake();
                self.update(|config| {
                    (config.tv, config.undo) = (None, None);
                    config.remembered.clear();
                }).await?;
                self.needs_pairing.store(false, Ordering::SeqCst);
            }
            Request::PowerOn => {
                self.off_for_remote.store(false, Ordering::SeqCst);
                self.wake(false).await?;
            }
            Request::PowerOff => {
                self.off_for_remote.store(false, Ordering::SeqCst);
                self.lost_signal.store(false, Ordering::SeqCst);
                self.cancel_wake();
                let _activity = self.begin("Turning off");
                c.power_off(None).await?;
            }
            Request::Screen { on } => c.set_screen(on).await?,
            Request::SetInput { id, keep } => self.change(&c, Change::Input(id), keep).await?,
            Request::SetVolume { volume } => c.set_volume(volume).await?,
            Request::SetMute { mute } => c.set_mute(mute).await?,
            Request::SetSettings { category, values, keep } => {
                self.change(&c, Change::Settings(category, values), keep).await?;
            }
            Request::Keep => {
                let _changing = self.changing.lock().await;
                self.settle().await?;
            }
            Request::Undo => {
                if self.live.read().await.config.undo.is_some() {
                    self.count_down(Duration::ZERO);
                }
            }
            Request::SetMacs { macs } => {
                if let Some(bad) = macs.iter().find(|m| wol::parse_mac(m).is_none()) {
                    anyhow::bail!("{bad:?} is not a MAC address");
                }
                self.update(|config| {
                    if let Some(tv) = &mut config.tv {
                        tv.macs = macs;
                    }
                })
                .await?;
            }
            Request::SetAutomation(automation) => {
                self.update(|config| config.automation = automation).await?;
            }
        }
        Ok(Response::Done)
    }

    /// Makes a change, arranging for it to be undone if it could leave the user
    /// unable to see the screen and they do not confirm it.
    async fn change(self: &Arc<Self>, c: &Controller, change: Change, keep: bool) -> Result<()> {
        let _changing = self.changing.lock().await;
        let config = self.live.read().await.config.clone();
        // Several changes in a row are undone together, back to before the first.
        let mut undo = config.undo.unwrap_or_default();
        let mut risky = false;
        match &change {
            Change::Input(id) => {
                let to_pc = config.automation.pc_input.as_ref() == Some(id);
                let before = if keep || to_pc { None } else { c.state().await?.input };
                if before.as_ref().is_none_or(|b| b == id) {
                    undo.input = None;
                } else {
                    risky = true;
                    undo.input = undo.input.or(before);
                }
            }
            Change::Settings(category, values) => {
                let olds = undo.settings.entry(category.clone()).or_default();
                for (key, value) in values {
                    if keep || !settings::is_risky(category, key, value) {
                        olds.remove(key);
                        continue;
                    }
                    let known = config.remembered.get(category).and_then(|v| v.get(key)).cloned();
                    let before = c.get_setting(category, key).await?.or(known);
                    if before.as_ref().is_some_and(|b| settings::same(b, value)) {
                        continue;
                    }
                    if !olds.contains_key(key) {
                        let before = before.or_else(|| settings::fallback(category, key));
                        let Some(before) = before else {
                            anyhow::bail!(
                                "the TV does not report {key}, so it could not be undone; \
                                 repeat with --keep to set it anyway"
                            );
                        };
                        olds.insert(key.clone(), before);
                    }
                    risky = true;
                }
            }
        }
        undo.settings.retain(|_, olds| !olds.is_empty());
        if undo.is_empty() {
            self.settle().await?;
        } else {
            // Saved before the change, in case the PC is reset during it.
            self.update(|config| config.undo = Some(undo)).await?;
        }

        let result = match &change {
            Change::Input(id) => c.set_input(id).await,
            Change::Settings(category, values) => c.set_settings(category, values).await,
        };
        if let (Ok(()), Change::Settings(category, values)) = (&result, &change) {
            self.remember(c, category, values).await;
        }
        if risky {
            // After a failure the TV may still have changed, so do not wait.
            self.count_down(if result.is_ok() { CONFIRM } else { Duration::ZERO });
        }
        Ok(result?)
    }

    /// Notes what was set, for settings the TV will not report itself.
    async fn remember(&self, c: &Controller, category: &str, values: &SettingValues) {
        let mut hidden = SettingValues::new();
        for (key, value) in values {
            if matches!(c.get_setting(category, key).await, Ok(None)) {
                hidden.insert(key.clone(), value.clone());
            }
        }
        if hidden.is_empty() {
            return;
        }
        let saved = self.update(|config| {
            config.remembered.entry(category.to_owned()).or_default().extend(hidden);
        });
        if let Err(error) = saved.await {
            tracing::warn!("cannot save: {error:#}");
        }
    }

    /// Forgets how to undo, making the changes permanent.
    async fn settle(&self) -> Result<()> {
        if self.live.read().await.config.undo.is_some() {
            self.update(|config| config.undo = None).await?;
        }
        if let Some(countdown) = self.countdown.lock().unwrap().take() {
            countdown.task.abort();
        }
        Ok(())
    }

    fn seconds_left(&self) -> u64 {
        let countdown = self.countdown.lock().unwrap();
        countdown.as_ref().map_or(0, |c| {
            c.until.saturating_duration_since(Instant::now()).as_millis().div_ceil(1000) as u64
        })
    }

    fn count_down(self: &Arc<Self>, wait: Duration) {
        let until = Instant::now() + wait;
        let engine = self.clone();
        let task = tokio::spawn(async move {
            sleep_until(until).await;
            let mut refused = 0;
            loop {
                {
                    let _changing = engine.changing.lock().await;
                    match engine.undo().await {
                        Ok(()) => return tracing::info!("unconfirmed changes undone"),
                        Err(Error::Rejected(error)) if refused == 2 => {
                            tracing::error!(error, "the TV will not undo the change, giving up");
                            return engine.forget_undo().await;
                        }
                        Err(Error::Rejected(_)) => refused += 1,
                        // Off or asleep: it has to happen once the TV is back.
                        Err(error) => tracing::debug!(%error, "cannot undo yet"),
                    }
                }
                sleep(Duration::from_secs(2)).await;
            }
        });
        let new = Countdown { until, task: task.abort_handle() };
        if let Some(old) = self.countdown.lock().unwrap().replace(new) {
            old.task.abort();
        }
    }

    async fn undo(&self) -> Result<(), Error> {
        let Some(undo) = self.live.read().await.config.undo.clone() else { return Ok(()) };
        let c = self.controller().await;
        for (category, values) in &undo.settings {
            c.set_settings(category, values).await?;
            self.remember(&c, category, values).await;
        }
        if let Some(input) = &undo.input {
            c.set_input(input).await?;
        }
        self.forget_undo().await;
        Ok(())
    }

    /// Unlike [`Self::settle`], usable from the countdown itself.
    async fn forget_undo(&self) {
        if let Err(error) = self.update(|config| config.undo = None).await {
            tracing::error!("cannot save: {error:#}");
        }
    }

    async fn status(&self) -> Status {
        let (config, c) = {
            let live = self.live.read().await;
            (live.config.clone(), live.controller.clone())
        };
        let state = if config.tv.is_some() {
            // An unreachable TV must not hold the window up.
            let result = within(Duration::from_millis(1500), c.state()).await;
            self.note(&result);
            result.unwrap_or_default()
        } else {
            TvState::default()
        };
        Status {
            tv: config.tv.map(|tv| TvInfo { name: tv.name, host: tv.host, macs: tv.macs }),
            needs_pairing: self.needs_pairing.load(Ordering::SeqCst),
            version: crate::update::VERSION.into(),
            remembered: config.remembered,
            undo_in: config.undo.is_some().then(|| self.seconds_left()),
            activity: self.activity.lock().unwrap().map(str::to_owned),
            state,
            automation: config.automation,
        }
    }
}

/// The input that must be showing before automation may darken the TV.
fn guard(automation: &Automation) -> Option<&str> {
    automation.pc_input.as_deref().filter(|_| automation.only_if_pc_input)
}

fn split_port(host: &str) -> (&str, Option<u16>) {
    match host.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') => match p.parse() {
            Ok(port) => (h, Some(port)),
            Err(_) => (host, None),
        },
        _ => (host, None),
    }
}
