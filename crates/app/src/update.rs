//! Looks for new versions and hands them to setup.

use std::{
    path::PathBuf,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::Result;
use futures_util::StreamExt;
use gpui_kit::*;
use tvlink_core::update::{Every, Found, Preferences, Source, TEST, Track, VERSION, newer, program_dir};

/// How long to wait after a check that failed, for example without a network.
const RETRY: Duration = Duration::from_secs(30 * 60);

pub enum State {
    Idle,
    /// The last check found nothing newer.
    Current,
    Available(Found),
    /// With the percentage fetched.
    Downloading(Found, u8),
    Installing(Found),
}

pub struct Updater {
    /// `None` when this copy cannot update itself.
    source: Option<Source>,
    chosen: Preferences,
    pub state: State,
    pub checking: bool,
    pub error: Option<String>,
    not_before: Instant,
}

struct Shared(Entity<Updater>);
impl Global for Shared {}

/// The user's own folder, for the download and the preferences.
pub fn folder() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("tvlink"))
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

/// Whether setup put this copy here. Others, such as one just built, are not its to replace.
pub fn installed() -> bool {
    let here = std::env::current_exe().ok().and_then(|exe| exe.parent()?.canonicalize().ok());
    cfg!(windows) && here.is_some() && here == program_dir().canonicalize().ok()
}

/// Starts the regular checks. `failed` says that the update before this start did not work.
pub fn init(failed: bool, cx: &mut App) {
    let source = if installed() { Source::built_in() } else { None };
    let active = source.is_some();
    let chosen = folder().map(|f| Preferences::load(&f.join("updates.toml"))).unwrap_or_default();
    let found = chosen.found.clone().filter(|f| active && newer(&f.release.version, VERSION));
    let state = match found {
        Some(found) => State::Available(found),
        None if chosen.checked.is_some() => State::Current,
        None => State::Idle,
    };
    let updater = cx.new(|_| Updater {
        source,
        chosen,
        state,
        checking: false,
        error: failed.then(|| format!("The update did not install. This is still version {VERSION}.")),
        // Leaves the network time to come up after signing in.
        not_before: Instant::now() + Duration::from_secs(if TEST { 1 } else { 20 }),
    });
    cx.set_global(Shared(updater.clone()));
    if !active {
        return;
    }
    cx.spawn(async move |cx| {
        let mut cleaned = false;
        loop {
            cx.background_executor().timer(Duration::from_secs(if TEST { 2 } else { 30 })).await;
            if !std::mem::replace(&mut cleaned, true) && let Some(folder) = folder() {
                // The helper of the last update is gone by now, and no download has started.
                let idle = updater.read_with(cx, |this, _| !this.busy());
                if idle {
                    let _ = std::fs::remove_dir_all(folder.join("update"));
                }
            }
            updater.update(cx, |this, cx| {
                if this.chosen.due(now()) && Instant::now() >= this.not_before {
                    this.check(false, cx);
                }
            });
        }
    })
    .detach();
}

pub fn shared(cx: &App) -> Entity<Updater> {
    cx.global::<Shared>().0.clone()
}

/// Runs `work` on a thread of its own.
pub async fn away<T: Send + 'static>(work: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    let (send, receive) = futures_channel::oneshot::channel();
    std::thread::spawn(move || {
        let _ = send.send(work());
    });
    receive.await?
}

impl Updater {
    pub fn supported(&self) -> bool {
        self.source.is_some()
    }

    pub fn has_nightly(&self) -> bool {
        self.source.as_ref().is_some_and(Source::has_nightly)
    }

    pub fn every(&self) -> Every {
        self.chosen.every
    }

    pub fn track(&self) -> Track {
        self.chosen.track
    }

    fn busy(&self) -> bool {
        matches!(self.state, State::Downloading(..) | State::Installing(_))
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let saved = folder().map(|f| self.chosen.save(&f.join("updates.toml")));
        if let Some(Err(e)) = saved {
            self.error = Some(format!("Could not save the update settings: {e:#}"));
        }
        cx.notify();
    }

    pub fn set_every(&mut self, every: Every, cx: &mut Context<Self>) {
        self.chosen.every = every;
        self.save(cx);
    }

    /// Changes the channel, and looks what is on it.
    pub fn set_track(&mut self, track: Track, cx: &mut Context<Self>) {
        if self.busy() || self.chosen.track == track {
            return;
        }
        self.chosen = Preferences { every: self.chosen.every, track, ..Default::default() };
        self.state = State::Idle;
        self.checking = false;
        self.save(cx);
        self.check(true, cx);
    }

    /// Only a check someone `asked` for reports that it failed.
    pub fn check(&mut self, asked: bool, cx: &mut Context<Self>) {
        let Some(source) = self.source.clone() else { return };
        if self.checking || self.busy() {
            return;
        }
        self.checking = true;
        if asked {
            self.error = None;
        }
        cx.notify();
        let track = self.chosen.track;
        cx.spawn(async move |this, cx| {
            let result = away(move || source.check(track, VERSION)).await;
            let _ = this.update(cx, |this, cx| {
                if this.chosen.track != track {
                    return; // the answer to an old question
                }
                this.checking = false;
                match result {
                    Ok(found) if !this.busy() => {
                        this.chosen.checked = Some(now());
                        this.chosen.found = found.clone();
                        this.state = found.map_or(State::Current, State::Available);
                        this.save(cx);
                    }
                    Ok(_) => {}
                    Err(e) => {
                        this.not_before = Instant::now() + RETRY;
                        if asked {
                            this.error = Some(format!("Could not check for updates: {e:#}"));
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Downloads the update and installs it, which ends this program.
    pub fn install(&mut self, cx: &mut Context<Self>) {
        let State::Available(found) = &self.state else { return };
        let (Some(source), Some(folder)) = (&self.source, folder()) else { return };
        let (found, folder, channel) = (found.clone(), folder.join("update"), source.channel(found.track));
        self.state = State::Downloading(found.clone(), 0);
        self.error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let (send, mut progress) = futures_channel::mpsc::unbounded();
            let fetch = away({
                let (release, folder) = (found.release.clone(), folder.clone());
                move || {
                    let mut last = 0;
                    channel.download(&release, &folder, |percent| {
                        if percent != last {
                            last = percent;
                            let _ = send.unbounded_send(percent);
                        }
                    })
                }
            });
            let shown = async {
                while let Some(percent) = progress.next().await {
                    let _ = this.update(cx, |this, cx| {
                        this.state = State::Downloading(found.clone(), percent);
                        cx.notify();
                    });
                }
            };
            let (mut result, ()) = futures_util::future::join(fetch, shown).await;
            if result.is_ok() {
                let _ = this.update(cx, |this, cx| {
                    this.state = State::Installing(found.clone());
                    cx.notify();
                });
                result = away(move || crate::elevate::start_update(&folder)).await;
            }
            let _ = this.update(cx, |this, cx| match result {
                // Setup cannot replace a running program.
                Ok(()) => cx.quit(),
                Err(e) => {
                    this.error = Some(format!("{e:#}"));
                    this.state = State::Available(found);
                    cx.notify();
                }
            });
        })
        .detach();
    }
}
