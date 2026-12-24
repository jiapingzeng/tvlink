//! Saves setups and switches between them, by hand or while a program runs.
//!
//! This outlives the window, since programs start whether it is open or not.

use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, bail};
use futures_channel::oneshot;
use gpui_kit::*;
use tvlink_core::{
    ipc::{Request, Response, Status, call},
    profiles::{self, Mode, Monitor, Profile, Profiles, Rule, Session, Setup, Step, TvSettings, Watch, covered, picture_mode, same_signal, tv_changes, tv_is_on, tv_now},
    transport::SettingValues,
};

use crate::{display, update::{away, folder}};

/// Time to confirm a profile that has not been used before.
const CONFIRM: Duration = Duration::from_secs(15);
const LOOK: Duration = Duration::from_secs(1);
/// How long the TV may take to follow a change of signal.
const SETTLE: Duration = Duration::from_secs(10);

pub const SUPPORTED: bool = cfg!(windows);

/// Why a profile is used.
enum Reason {
    Chosen,
    /// Until this program ends. It may still have to start.
    Program { name: String, running: bool },
}

pub struct Runner {
    path: Option<PathBuf>,
    all: Profiles,
    watch: Watch,
    /// What the TV's display can do, as far as known.
    pub modes: Vec<Mode>,
    /// The displays as they were last seen.
    now: Vec<Monitor>,
    /// A switch or a save is in progress.
    pub busy: bool,
    /// The profile that is being switched to.
    pub switching: Option<u32>,
    /// When a profile that is being tried is taken back.
    until: Option<Instant>,
    pub error: Option<String>,
    /// Why the file could not be read. It must not be overwritten then.
    locked: Option<String>,
}

struct Shared(Entity<Runner>);
impl Global for Shared {}

pub fn shared(cx: &App) -> Entity<Runner> {
    cx.global::<Shared>().0.clone()
}

fn status() -> Result<Status> {
    match call(&Request::Status)? {
        Response::Status(status) => Ok(*status),
        _ => bail!("the tvlink service gave an unexpected answer"),
    }
}

/// Waits up to `patience` for the TV to be on and settled in the kind of signal
/// that `wanted` is for.
fn ready(wanted: &Setup, patience: Duration) -> Result<Status> {
    let start = Instant::now();
    loop {
        let status = status();
        let waited = start.elapsed() >= patience;
        match status {
            Ok(status) if tv_is_on(&status) => {
                let now = tv_now(&status);
                let same = match (picture_mode(&wanted.tv), picture_mode(&now)) {
                    (Some(wanted), Some(now)) => same_signal(wanted, now),
                    _ => true,
                };
                if same || waited {
                    return Ok(status);
                }
            }
            Ok(_) if waited => bail!("the TV is off"),
            Err(e) if waited => return Err(e),
            _ => {}
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

fn set_tv(wanted: &Setup, keep: bool, patience: Duration) -> Result<()> {
    let mut now = tv_now(&ready(wanted, patience)?);
    let mut refused = Vec::new();
    let mut set = |category: &str, key: &str, label: &'static str, value| {
        let values = SettingValues::from([(key.to_owned(), value)]);
        if call(&Request::SetSettings { category: category.into(), values, keep }).is_err() {
            refused.push(label);
        }
    };
    // Each mode has its own values, so look again after changing it.
    if let Some((mode, value)) = tv_changes(&wanted.tv, &now).into_iter().find(|(s, _)| s.key == "pictureMode") {
        set(mode.category, mode.key, mode.label, value);
        std::thread::sleep(Duration::from_millis(500));
        now = tv_now(&status()?);
    }
    for (setting, value) in tv_changes(&wanted.tv, &now) {
        if setting.key != "pictureMode" {
            set(setting.category, setting.key, setting.label, value);
        }
    }
    if !refused.is_empty() {
        bail!("it did not accept {}", refused.join(", "));
    }
    Ok(())
}

/// What `wanted` means for the displays there are now.
fn displays(wanted: &Setup) -> Result<Option<Vec<Monitor>>> {
    if wanted.display.is_some() || wanted.screen.is_empty() {
        return Ok(wanted.display.clone());
    }
    let now = display::current()?;
    let which = profiles::tv_display(&now).context("no display")?;
    wanted.screen.resolve(&now, which, &display::modes(&now[which])?).map(Some)
}

/// Switches displays and TV. A problem with the TV alone is only a remark, as the
/// PC can be used without it.
fn switch(wanted: &Setup, keep: bool, remember: bool, mut patience: Duration) -> Result<Option<String>> {
    if let Some(monitors) = displays(wanted)?
        && (remember || !profiles::in_place(&monitors, &display::current()?))
    {
        display::apply(&monitors, remember)?;
        // The TV loses the picture for a moment and then recognises the signal.
        std::thread::sleep(Duration::from_secs(2));
        patience = patience.max(SETTLE);
    }
    if wanted.tv.is_empty() {
        return Ok(None);
    }
    Ok(set_tv(wanted, keep, patience).err().map(|e| format!("The TV was not fully switched: {e:#}.")))
}

/// How things are now, as far as `wanted` would change them.
fn before(wanted: &Setup) -> Result<Setup> {
    let display = if wanted.display.is_some() || !wanted.screen.is_empty() { Some(display::current()?) } else { None };
    let tv = match status() {
        Ok(status) if !wanted.tv.is_empty() && tv_is_on(&status) => covered(&wanted.tv, &tv_now(&status)),
        _ => Default::default(),
    };
    Ok(Setup { tv, display, ..Setup::default() })
}

pub fn init(cx: &mut App) {
    let path = folder().filter(|_| SUPPORTED).map(|f| f.join("profiles.toml"));
    let (all, error) = match path.as_deref().map(Profiles::load) {
        Some(Err(e)) => (Profiles::default(), Some(format!("Your profiles could not be read: {e:#}"))),
        Some(Ok(all)) => (all, None),
        None => (Profiles::default(), None),
    };
    let runner = cx.new(|_| Runner {
        path,
        all,
        watch: Watch::default(),
        modes: Vec::new(),
        now: Vec::new(),
        busy: false,
        switching: None,
        until: None,
        locked: error.clone(),
        error,
    });
    cx.set_global(Shared(runner.clone()));
    if !SUPPORTED {
        return;
    }
    runner.update(cx, |this, cx| match &this.all.session {
        // The app went away in the middle of it.
        Some(Session { program: Some(_), .. }) => this.watch.begin(true),
        Some(_) => this.go_back(Duration::from_secs(60), None, cx),
        None => {}
    });
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(LOOK).await;
            // During a switch the look waits, and then still finds what changed.
            let wanted = runner.read_with(cx, |this, _| {
                !this.busy && this.until.is_none() && (!this.all.rules.is_empty() || this.all.session.is_some())
            });
            if !wanted {
                continue;
            }
            let Ok(running) = away(|| Ok(display::running())).await else { continue };
            runner.update(cx, |this, cx| {
                if this.busy || this.until.is_some() {
                    return;
                }
                let session = this.all.session.as_ref().and_then(|s| s.program.as_deref());
                match this.watch.look(&this.all.rules, session, &running) {
                    Some(Step::Start(name)) => this.start_program(name, true, None, cx),
                    Some(Step::End) => this.go_back(Duration::from_secs(3), None, cx),
                    None => {}
                }
            });
        }
    })
    .detach();
}

impl Runner {
    pub fn profiles(&self) -> &[Profile] {
        &self.all.profiles
    }

    /// Ready-made profiles that have not been added.
    pub fn presets(&self) -> Vec<(String, Setup)> {
        let mut all = profiles::presets(&self.modes);
        all.retain(|(name, _)| !self.all.profiles.iter().any(|p| p.name == *name));
        all
    }

    /// Whether HDR is on, or `None` without HDR.
    pub fn hdr(&self) -> Option<bool> {
        self.now.get(profiles::tv_display(&self.now)?)?.hdr
    }

    /// Whether everything is the way a profile wants it.
    pub fn is_current(&self, profile: &Profile, tv: &TvSettings) -> bool {
        let Setup { screen, tv: wanted, .. } = &profile.setup;
        let shown = screen.is_empty()
            || profiles::tv_display(&self.now)
                .and_then(|which| screen.resolve(&self.now, which, &self.modes).ok())
                .is_some_and(|display| profiles::in_place(&display, &self.now));
        shown && tv_changes(wanted, tv).is_empty()
    }

    /// Looks how the displays are set, and with `modes` also what they offer.
    pub fn look_at_display(&mut self, modes: bool, cx: &mut Context<Self>) {
        if !SUPPORTED {
            return;
        }
        cx.spawn(async move |this, cx| {
            let found = away(move || {
                let now = display::current()?;
                let which = profiles::tv_display(&now).context("no display")?;
                let modes = if modes { Some(display::modes(&now[which])?) } else { None };
                Ok((now, modes))
            });
            // Without an answer there is just less to choose from.
            let Ok((now, modes)) = found.await else { return };
            let _ = this.update(cx, |this, cx| {
                this.now = now;
                this.modes = modes.unwrap_or(std::mem::take(&mut this.modes));
                cx.notify();
            });
        })
        .detach();
    }

    pub fn rules(&self) -> &[Rule] {
        &self.all.rules
    }

    pub fn get(&self, id: u32) -> Option<&Profile> {
        self.all.get(id)
    }

    /// The profile that is in use for a program, and that program.
    pub fn in_use(&self) -> Option<(u32, &str)> {
        let session = self.all.session.as_ref()?;
        Some((session.profile, session.program.as_deref()?))
    }

    /// Seconds left to confirm the profile that is being tried.
    pub fn undo_in(&self) -> Option<u64> {
        let left = self.until?.saturating_duration_since(Instant::now());
        Some(left.as_millis().div_ceil(1000) as u64)
    }

    fn save(&mut self, cx: &mut Context<Self>) -> bool {
        cx.notify();
        let Some(path) = self.path.as_ref().filter(|_| self.locked.is_none()) else { return false };
        match self.all.save(path) {
            Ok(()) => true,
            Err(e) => {
                self.error = Some(format!("Your profiles could not be saved: {e:#}"));
                false
            }
        }
    }

    /// Whether something else has to finish first.
    fn occupied(&mut self, cx: &mut Context<Self>) -> bool {
        if self.locked.is_some() {
            self.error = self.locked.clone();
            cx.notify();
        }
        self.busy || self.until.is_some() || self.locked.is_some()
    }

    /// Adds a profile, or changes the one with `id`.
    pub fn put(&mut self, id: Option<u32>, name: &str, setup: Setup, cx: &mut Context<Self>) {
        if self.occupied(cx) {
            return;
        }
        match id.and_then(|id| self.all.profiles.iter_mut().find(|p| p.id == id)) {
            Some(old) => {
                // With other settings it has to be confirmed again.
                old.confirmed &= old.setup == setup;
                (old.name, old.setup) = (name.to_owned(), setup);
            }
            None => drop(self.all.add(name, setup)),
        }
        self.save(cx);
    }

    pub fn delete(&mut self, id: u32, cx: &mut Context<Self>) {
        self.all.remove(id);
        self.save(cx);
    }

    pub fn set_rule(&mut self, rule: Rule, cx: &mut Context<Self>) {
        self.all.set_rule(rule);
        self.save(cx);
    }

    pub fn remove_rule(&mut self, program: &str, cx: &mut Context<Self>) {
        self.all.rules.retain(|r| r.program != program);
        self.save(cx);
    }

    pub fn choose(&mut self, id: u32, cx: &mut Context<Self>) {
        self.begin(id, Reason::Chosen, None, cx);
    }

    /// Switches for a program that has a rule. `done` is dropped when finished.
    pub fn start_program(&mut self, name: String, running: bool, done: Option<oneshot::Sender<()>>, cx: &mut Context<Self>) {
        // The rule has the name as people write it.
        let Some((id, name)) = self.all.rule(&name).map(|r| (r.profile, r.program.clone())) else { return };
        if self.in_use().is_some() {
            return;
        }
        match self.get(id) {
            Some(p) if !p.confirmed => {
                self.error = Some(format!(
                    "{name} started, but “{}” was not used. Choose Use once and keep it, so that tvlink knows you can see the screen with it.",
                    p.name
                ));
                cx.notify();
            }
            Some(_) => self.begin(id, Reason::Program { name, running }, done, cx),
            None => {}
        }
    }

    fn begin(&mut self, id: u32, reason: Reason, done: Option<oneshot::Sender<()>>, cx: &mut Context<Self>) {
        let Some(profile) = self.get(id).cloned() else { return };
        if self.occupied(cx) {
            return;
        }
        self.error = None;
        let trial = !profile.confirmed;
        if trial && let Some((_, program)) = self.in_use() {
            self.error = Some(format!("Close {program} first. This profile has not been confirmed yet."));
            return cx.notify();
        }
        (self.busy, self.switching) = (true, Some(id));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let _done = done;
            let wanted = profile.setup.clone();
            let old = away(move || before(&wanted)).await;
            let (program, running) = match reason {
                Reason::Chosen => (None, false),
                Reason::Program { name, running } => (Some(name), running),
            };
            let temporary = trial || program.is_some();
            // The way back is on disk before anything changes.
            let ready = this.update(cx, |this, cx| {
                let old = match old {
                    Ok(old) => old,
                    Err(e) => {
                        this.switching = None;
                        (this.busy, this.error) = (false, Some(format!("{e:#}")));
                        cx.notify();
                        return None;
                    }
                };
                this.watch.begin(running);
                this.all.session =
                    temporary.then(|| Session { profile: id, program, before: old.clone() });
                if !this.save(cx) {
                    (this.busy, this.switching, this.all.session) = (false, None, None);
                    return None;
                }
                Some(old)
            });
            let Ok(Some(old)) = ready else { return };

            let wanted = profile.setup.clone();
            let result = away(move || {
                let remark = switch(&wanted, !trial, !temporary, Duration::from_secs(3));
                if remark.is_err() {
                    // It may have come half way.
                    let _ = switch(&old, true, false, Duration::from_secs(3));
                }
                // The service counts down as well, from its last risky change.
                let left = status().ok().and_then(|s| s.undo_in).map(Duration::from_secs);
                Ok((remark?, left))
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                this.switching = None;
                this.look_at_display(false, cx);
                match result {
                    Ok((remark, left)) => {
                        this.error = remark;
                        if trial {
                            this.count_down(left.map_or(CONFIRM, |left| left.min(CONFIRM)), cx);
                        }
                    }
                    Err(e) => {
                        this.error = Some(format!("“{}” could not be used: {e:#}.", profile.name));
                        this.all.session = None;
                        this.save(cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn count_down(&mut self, wait: Duration, cx: &mut Context<Self>) {
        self.until = Some(Instant::now() + wait);
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(250)).await;
                let more = this.update(cx, |this, cx| {
                    let Some(until) = this.until else { return false };
                    if Instant::now() >= until {
                        this.undo(cx);
                        return false;
                    }
                    cx.notify();
                    true
                });
                if !matches!(more, Ok(true)) {
                    return;
                }
            }
        })
        .detach();
    }

    /// Accepts the profile that is being tried.
    pub fn keep(&mut self, cx: &mut Context<Self>) {
        if self.until.take().is_none() {
            return;
        }
        let Some(id) = self.all.session.take().map(|s| s.profile) else { return };
        let screen = self.get(id).is_some_and(|p| !p.setup.screen.is_empty() || p.setup.display.is_some());
        if let Some(profile) = self.all.profiles.iter_mut().find(|p| p.id == id) {
            profile.confirmed = true;
        }
        self.busy = true;
        self.save(cx);
        cx.spawn(async move |this, cx| {
            let result = away(move || {
                // Without a TV there is nothing for the service to keep.
                let _ = call(&Request::Keep);
                if screen { display::apply(&display::current()?, true) } else { Ok(()) }
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                if let Err(e) = result {
                    this.error = Some(format!("Windows may forget this display setup: {e:#}"));
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Goes back from the profile that is being tried.
    pub fn undo(&mut self, cx: &mut Context<Self>) {
        if self.until.take().is_some() {
            self.go_back(Duration::from_secs(3), None, cx);
        }
    }

    /// Restores what was there before the session. `done` is dropped when finished.
    fn go_back(&mut self, patience: Duration, done: Option<oneshot::Sender<()>>, cx: &mut Context<Self>) {
        let Some(session) = self.all.session.clone() else { return };
        self.busy = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let _done = done;
            let result = away(move || switch(&session.before, true, false, patience)).await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                this.look_at_display(false, cx);
                this.all.session = None;
                match result {
                    Ok(remark) => this.error = remark.or(this.error.take()),
                    Err(e) => this.error = Some(format!("Your previous setup could not be restored: {e:#}.")),
                }
                this.save(cx);
            });
        })
        .detach();
    }

    /// Call before quitting: nobody would be left to put things back.
    pub fn wind_up(&mut self, cx: &mut Context<Self>) -> oneshot::Receiver<()> {
        let (done, finished) = oneshot::channel();
        self.until = None;
        if !self.busy {
            self.go_back(Duration::from_secs(1), Some(done), cx);
        }
        finished
    }
}

/// `tvlink-app --play Game.exe -- command…`: switches, then runs the command. For
/// games that look at the display only as they start.
pub fn play(mut args: impl Iterator<Item = String>) -> Result<i32> {
    let program = args.next().context("which program?")?;
    let command: Vec<String> = args.skip_while(|a| a == "--").collect();
    let (file, rest) = command.split_first().context("no command to run")?;
    // A game that cannot have its profile should still start.
    if let Err(e) = crate::single::ask_to_play(&program, Duration::from_secs(25)) {
        eprintln!("{e:#}");
    }
    let ended = std::process::Command::new(file).args(rest).status().with_context(|| format!("starting {file}"))?;
    Ok(ended.code().unwrap_or(1))
}
