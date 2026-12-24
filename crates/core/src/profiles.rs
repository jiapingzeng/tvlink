//! Saved setups of the PC's displays and the TV, and the programs that ask for one.
//!
//! This is only the bookkeeping. The app does the switching, since a service
//! cannot change the displays of whoever is signed in.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::Path,
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    ipc::Status,
    settings::{SETTINGS, Setting, find, number, same},
    transport::{PowerState, SettingValues},
};

pub type TvSettings = BTreeMap<String, SettingValues>;

/// One display that is in use.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Monitor {
    /// Windows' lasting name for it. The numbers it uses change with a restart.
    pub path: String,
    pub name: String,
    pub width: u32,
    pub height: u32,
    /// Top left corner on the desktop; the main display is at 0, 0.
    pub x: i32,
    pub y: i32,
    pub rotation: i32,
    pub scaling: i32,
    /// `None` when the display has no HDR.
    pub hdr: Option<bool>,
    pub signal: Signal,
}

/// The exact timing on the cable, which is what tells custom resolutions apart.
/// Without a pixel rate, Windows chooses the timing for the refresh rate.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signal {
    pub pixel_rate: u64,
    /// Numerator and denominator.
    pub h_sync: (u32, u32),
    pub v_sync: (u32, u32),
    pub active: (u32, u32),
    pub total: (u32, u32),
    pub standard: u32,
    pub scan_line: i32,
}

impl Signal {
    pub fn is_open(&self) -> bool {
        self.pixel_rate == 0
    }
}

impl Monitor {
    pub fn hertz(&self) -> u32 {
        let (n, d) = self.signal.v_sync;
        if d == 0 { 0 } else { (f64::from(n) / f64::from(d)).round() as u32 }
    }
}

/// How things are set. A part that is left out is left alone.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Setup {
    pub screen: Screen,
    pub tv: TvSettings,
    /// Every display exactly as it was, for going back.
    pub display: Option<Vec<Monitor>>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    pub id: u32,
    pub name: String,
    /// Whether someone has seen the screen with it and said so.
    pub confirmed: bool,
    pub setup: Setup,
}

/// Use a profile for as long as a program runs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    /// File name, such as `Game.exe`.
    pub program: String,
    pub title: String,
    pub profile: u32,
}

/// A switch that will be taken back.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Session {
    pub profile: u32,
    /// Until this program ends, or `None` while waiting to be confirmed.
    pub program: Option<String>,
    pub before: Setup,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Profiles {
    pub profiles: Vec<Profile>,
    pub rules: Vec<Rule>,
    /// Kept on disk, so that a crash does not lose the way back.
    pub session: Option<Session>,
}

impl Profiles {
    /// A file that cannot be read is an error, so that it is never overwritten.
    pub fn load(path: &Path) -> Result<Self> {
        match fs::read_to_string(path) {
            Ok(text) => toml::from_str(&text).with_context(|| format!("reading {}", path.display())),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        fs::create_dir_all(path.parent().context("no folder")?)?;
        let new = path.with_extension("tmp");
        fs::write(&new, toml::to_string_pretty(self)?)?;
        fs::rename(&new, path).with_context(|| format!("writing {}", path.display()))
    }

    pub fn get(&self, id: u32) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.id == id)
    }

    /// Adds a profile and returns its id.
    pub fn add(&mut self, name: &str, setup: Setup) -> u32 {
        let id = self.profiles.iter().map(|p| p.id).max().unwrap_or(0) + 1;
        self.profiles.push(Profile { id, name: name.to_owned(), confirmed: false, setup });
        id
    }

    pub fn remove(&mut self, id: u32) {
        self.profiles.retain(|p| p.id != id);
        self.rules.retain(|r| r.profile != id);
    }

    pub fn rule(&self, program: &str) -> Option<&Rule> {
        self.rules.iter().find(|r| r.program.eq_ignore_ascii_case(program))
    }

    /// Sets which profile a program uses.
    pub fn set_rule(&mut self, rule: Rule) {
        match self.rules.iter_mut().find(|r| r.program.eq_ignore_ascii_case(&rule.program)) {
            Some(old) => *old = rule,
            None => self.rules.push(rule),
        }
    }
}

/// The TV's settings as far as they are known: as reported, or as last set here.
pub fn tv_now(status: &Status) -> TvSettings {
    let mut now = TvSettings::new();
    for Setting { category, key, .. } in SETTINGS {
        let from = |all: &TvSettings| all.get(*category)?.get(*key).cloned();
        if let Some(value) = from(&status.state.settings).or_else(|| from(&status.remembered)) {
            now.entry((*category).into()).or_default().insert((*key).into(), value);
        }
    }
    now
}

pub fn tv_is_on(status: &Status) -> bool {
    matches!(status.state.power, PowerState::On | PowerState::ScreenOff)
}

/// What `wanted` would change, in the window's order. The picture mode comes
/// first, because the TV keeps the other values separately for each mode.
pub fn tv_changes(wanted: &TvSettings, now: &TvSettings) -> Vec<(&'static Setting, Value)> {
    let value = |all: &TvSettings, s: &Setting| all.get(s.category)?.get(s.key).cloned();
    SETTINGS
        .iter()
        .filter_map(|s| Some((s, value(wanted, s)?)))
        .filter(|(s, new)| value(now, s).is_none_or(|old| !same(&old, new)))
        .collect()
}

/// The part of `now` that switching to `wanted` could change.
pub fn covered(wanted: &TvSettings, now: &TvSettings) -> TvSettings {
    let mut part = now.clone();
    part.retain(|category, values| {
        values.retain(|key, _| wanted.get(category).is_some_and(|w| w.contains_key(key)));
        !values.is_empty()
    });
    part
}

/// Picture modes are named for the signal: SDR, HDR or Dolby Vision.
pub fn same_signal(a: &str, b: &str) -> bool {
    let kind = |mode: &str| (mode.starts_with("hdr"), mode.starts_with("dolby"));
    kind(a) == kind(b)
}

pub fn picture_mode(tv: &TvSettings) -> Option<&str> {
    tv.get("picture")?.get("pictureMode")?.as_str()
}

impl Setup {
    /// One line on what is in it.
    pub fn summary(&self) -> String {
        let mut parts = self.screen.summary();
        for m in self.display.iter().flatten() {
            let hdr = match m.hdr {
                Some(true) => ", HDR",
                _ => "",
            };
            parts.push(format!("{} × {} at {} Hz{hdr}", m.width, m.height, m.hertz()));
        }
        let mut more: usize = self.tv.values().map(|v| v.len()).sum();
        if let Some(mode) = picture_mode(&self.tv)
            && let Some(setting) = find("picture", "pictureMode")
        {
            more -= 1;
            parts.extend(setting.choices(Some(mode)).into_iter().find(|(v, _)| v == mode).map(|(_, l)| l));
        }
        if let Some(level) = self.tv.get("picture").and_then(|p| number(p.get("backlight")?)) {
            more -= 1;
            parts.push(format!("brightness {level}"));
        }
        match more {
            0 => {}
            1 => parts.push("1 more TV setting".into()),
            n => parts.push(format!("{n} more TV settings")),
        }
        parts.join(" · ")
    }
}

/// A size and refresh rate that a display offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    pub hertz: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Rate {
    /// Whatever the display can do at most when the profile is used.
    Highest,
    Exactly(u32),
}

/// What a profile wants of the TV's display. What is left out stays as it is.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Screen {
    pub size: Option<(u32, u32)>,
    pub rate: Option<Rate>,
    pub hdr: Option<bool>,
}

/// Which display is meant: the TV, or else the main one.
pub fn tv_display(now: &[Monitor]) -> Option<usize> {
    now.iter().position(|m| m.name.starts_with("LG TV")).or_else(|| now.iter().position(|m| (m.x, m.y) == (0, 0)))
}

/// Sizes to choose from, largest first.
pub fn sizes(modes: &[Mode]) -> Vec<(u32, u32)> {
    let all: BTreeSet<_> = modes.iter().map(|m| (m.width, m.height)).collect();
    all.into_iter().rev().collect()
}

/// Refresh rates to choose from at `size`, or at any if there is none. Windows
/// also lists 119 for 119.88 Hz and so on, which would only confuse.
pub fn rates(modes: &[Mode], size: Option<(u32, u32)>) -> Vec<u32> {
    let fits = |m: &&Mode| size.is_none_or(|s| s == (m.width, m.height));
    let all: BTreeSet<_> = modes.iter().filter(fits).map(|m| m.hertz).collect();
    all.iter().rev().copied().filter(|hz| !all.contains(&(hz + 1))).collect()
}

impl Screen {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// The whole display setup this leads to from `now`, where display number
    /// `which` offers `modes`.
    pub fn resolve(&self, now: &[Monitor], which: usize, modes: &[Mode]) -> Result<Vec<Monitor>> {
        let old = now.get(which).context("no display")?;
        let size = self.size.unwrap_or((old.width, old.height));
        let offered: Vec<u32> = modes.iter().filter(|m| (m.width, m.height) == size).map(|m| m.hertz).collect();
        let most = offered.iter().max().copied();
        let most = most.with_context(|| format!("the display does not offer {} × {}", size.0, size.1))?;
        let hertz = match self.rate {
            Some(Rate::Exactly(hertz)) if !offered.contains(&hertz) => {
                bail!("the display does not offer {} × {} at {hertz} Hz", size.0, size.1)
            }
            Some(Rate::Exactly(hertz)) => hertz,
            None if offered.contains(&old.hertz()) => old.hertz(),
            _ => most,
        };
        if self.hdr == Some(true) && old.hdr.is_none() {
            bail!("the display does not offer HDR");
        }
        let mut m = Monitor { width: size.0, height: size.1, ..old.clone() };
        // Any size can be shown within a full 4K picture, which every LG TV takes. So
        // the timing stays if the cable already carries that at the right speed.
        if old.hertz() != hertz || (size != (old.width, old.height) && old.signal.active != (3840, 2160)) {
            m.signal = Signal { v_sync: (hertz, 1), scan_line: 1, ..Signal::default() };
        }
        if size != (old.width, old.height) {
            m.scaling = if size == (3840, 2160) { UNSCALED } else { FIT };
        }
        let mut display = now.to_vec();
        // Nothing is said about HDR on the others, nor here if it is left out.
        display.iter_mut().for_each(|m| m.hdr = None);
        m.hdr = self.hdr.filter(|_| old.hdr.is_some());
        display[which] = m;
        Ok(display)
    }

    fn summary(&self) -> Vec<String> {
        let rate = self.rate.map(|r| match r {
            Rate::Highest => "highest refresh rate".to_owned(),
            Rate::Exactly(hz) => format!("{hz} Hz"),
        });
        let size = self.size.map(|(w, h)| format!("{w} × {h}"));
        let hdr = self.hdr.map(|on| if on { "HDR on" } else { "HDR off" }.to_owned());
        [size, rate, hdr].into_iter().flatten().collect()
    }
}

impl From<&Monitor> for Screen {
    fn from(m: &Monitor) -> Self {
        Self { size: Some((m.width, m.height)), rate: Some(Rate::Exactly(m.hertz())), hdr: m.hdr }
    }
}

/// Ready-made profiles for a display that offers `modes`.
pub fn presets(modes: &[Mode]) -> Vec<(String, Setup)> {
    let is_wide = |&(w, h): &(u32, u32)| w >= 2560 && (2.3..2.45).contains(&(f64::from(w) / f64::from(h)));
    let sizes = sizes(modes);
    let full = sizes.iter().find(|s| **s == (3840, 2160)).map(|s| {
        (format!("4K at {} Hz", rates(modes, Some(*s))[0]), *s)
    });
    let wide = sizes.iter().find(|s| is_wide(s)).map(|s| ("Ultrawide 21:9".to_owned(), *s));
    let setup = |size| Setup {
        screen: Screen { size: Some(size), rate: Some(Rate::Highest), hdr: None },
        ..Setup::default()
    };
    [full, wide].into_iter().flatten().map(|(name, size)| (name, setup(size))).collect()
}

/// Windows' numbers for showing a picture as it is, and for fitting it in without
/// stretching.
const UNSCALED: i32 = 1;
const FIT: i32 = 4;

/// Whether `now` is what `wanted` asks for. Details it leaves open do not matter.
pub fn in_place(wanted: &[Monitor], now: &[Monitor]) -> bool {
    let fits = |(w, n): (&Monitor, &Monitor)| {
        let hdr = w.hdr.is_none() || w.hdr == n.hdr;
        let open = w.signal.is_open();
        let place = |m: &Monitor| (m.path.clone(), m.width, m.height, m.x, m.y, m.rotation);
        hdr && place(w) == place(n) && if open { w.hertz() == n.hertz() } else { w.signal == n.signal && w.scaling == n.scaling }
    };
    wanted.len() == now.len() && wanted.iter().zip(now).all(fits)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Start(String),
    End,
}

/// Notices programs starting and ending, from regular looks at what is running.
#[derive(Debug, Default)]
pub struct Watch {
    /// Of the programs with a rule, those that were running last time. A program
    /// that ran before its rule was made has to start again to count.
    running: Option<BTreeSet<String>>,
    known: BTreeSet<String>,
    /// Looks since the session's program was last there.
    missed: u32,
    /// Whether it has been there at all.
    appeared: bool,
}

impl Watch {
    /// Some games start themselves again, so a short absence is not an end.
    pub const GONE: u32 = 5;
    /// A game started through tvlink may show a launcher first.
    pub const NEVER_CAME: u32 = 180;

    /// Call when a session starts, saying whether its program is running already.
    pub fn begin(&mut self, appeared: bool) {
        (self.missed, self.appeared) = (0, appeared);
    }

    /// `running` holds lower-case file names.
    pub fn look(&mut self, rules: &[Rule], session: Option<&str>, running: &BTreeSet<String>) -> Option<Step> {
        let wanted: BTreeSet<String> = rules.iter().map(|r| r.program.to_lowercase()).collect();
        let now: BTreeSet<String> = wanted.intersection(running).cloned().collect();
        let before = self.running.replace(now.clone());
        let known = std::mem::replace(&mut self.known, wanted);

        if let Some(program) = session {
            if running.contains(&program.to_lowercase()) {
                (self.appeared, self.missed) = (true, 0);
                return None;
            }
            self.missed += 1;
            let limit = if self.appeared { Self::GONE } else { Self::NEVER_CAME };
            return (self.missed >= limit).then_some(Step::End);
        }
        let before = before?;
        now.into_iter().find(|p| known.contains(p) && !before.contains(p)).map(Step::Start)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn tv(values: &[(&str, &str, Value)]) -> TvSettings {
        let mut all = TvSettings::new();
        for (category, key, value) in values {
            all.entry((*category).into()).or_default().insert((*key).into(), value.clone());
        }
        all
    }

    fn monitor() -> Monitor {
        Monitor {
            path: r"\\?\DISPLAY#GSM#1".into(),
            width: 3840,
            height: 2160,
            hdr: Some(true),
            signal: Signal { v_sync: (119_880, 1000), pixel_rate: 1_188_000_000, ..Signal::default() },
            ..Monitor::default()
        }
    }

    #[test]
    fn a_file_survives_and_a_broken_one_is_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/profiles.toml");
        assert_eq!(Profiles::load(&path).unwrap(), Profiles::default());
        let mut all = Profiles::default();
        assert!(all.rules.is_empty(), "nothing triggers a profile until someone picks it");
        let setup = Setup {
            tv: tv(&[("picture", "pictureMode", json!("hdrGame")), ("other", "blackStabilizer", json!(12))]),
            screen: Screen { size: Some((3840, 1600)), rate: Some(Rate::Exactly(120)), hdr: Some(true) },
            display: Some(vec![monitor()]),
        };
        let id = all.add("Games", setup.clone());
        all.set_rule(Rule { program: "Game.exe".into(), title: "Game".into(), profile: id });
        all.session = Some(Session { profile: id, program: Some("Game.exe".into()), before: setup });
        all.save(&path).unwrap();
        all.save(&path).unwrap();
        assert_eq!(Profiles::load(&path).unwrap(), all);
        fs::write(&path, "profiles = 1").unwrap();
        assert!(Profiles::load(&path).is_err());
    }

    #[test]
    fn removing_a_profile_takes_its_programs_along() {
        let mut all = Profiles::default();
        let (a, b) = (all.add("A", Setup::default()), all.add("B", Setup::default()));
        assert_ne!(a, b);
        all.set_rule(Rule { program: "Game.exe".into(), title: String::new(), profile: a });
        all.set_rule(Rule { program: "game.EXE".into(), title: String::new(), profile: b });
        assert_eq!((all.rules.len(), all.rule("GAME.exe").unwrap().profile), (1, b));
        all.remove(b);
        assert!(all.rules.is_empty() && all.get(a).is_some());
    }

    #[test]
    fn only_differences_are_sent_with_the_mode_first() {
        let now = tv(&[
            ("picture", "pictureMode", json!("cinema")),
            ("picture", "backlight", json!("50")),
            ("picture", "contrast", json!(85)),
        ]);
        let wanted = tv(&[
            ("other", "gameOptimization", json!("on")),
            ("picture", "backlight", json!(50)),
            ("picture", "contrast", json!(90)),
            ("picture", "pictureMode", json!("game")),
        ]);
        let changes: Vec<_> = tv_changes(&wanted, &now).iter().map(|(s, _)| s.key).collect();
        assert_eq!(changes, ["pictureMode", "contrast", "gameOptimization"]);
        assert!(tv_changes(&now, &now).is_empty());
        let part = covered(&tv(&[("picture", "contrast", json!(1))]), &now);
        assert_eq!(part, tv(&[("picture", "contrast", json!(85))]));
    }

    #[test]
    fn a_summary_says_what_is_in_it() {
        let tv = tv(&[("picture", "pictureMode", json!("hdrGame")), ("picture", "backlight", json!("80")), ("picture", "color", json!(5))]);
        let setup = Setup { tv, screen: Screen::from(&monitor()), display: None };
        assert_eq!(setup.summary(), "3840 × 2160 · 120 Hz · HDR on · HDR Game Optimizer · brightness 80 · 1 more TV setting");
        assert!(same_signal("hdrGame", "hdrCinema") && !same_signal("hdrGame", "game"));
    }

    fn modes(list: &[(u32, u32, u32)]) -> Vec<Mode> {
        list.iter().map(|&(width, height, hertz)| Mode { width, height, hertz }).collect()
    }

    #[test]
    fn a_choice_is_turned_into_what_the_display_offers() {
        let signal = Signal { active: (3840, 2160), ..monitor().signal };
        let side = Monitor { path: "side".into(), x: 3840, ..monitor() };
        let now = [side, Monitor { name: "LG TV SSCR2".into(), height: 1600, signal: signal.clone(), ..monitor() }];
        assert_eq!(tv_display(&now), Some(1));
        let c2 = modes(&[(4096, 2160, 120), (3840, 2160, 60), (3840, 2160, 119), (3840, 2160, 120), (3840, 1600, 60), (3840, 1600, 120)]);
        assert_eq!(rates(&c2, Some((3840, 2160))), [120, 60]);

        let all = presets(&c2);
        assert_eq!(all.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(), ["4K at 120 Hz", "Ultrawide 21:9"]);
        let full = all[0].1.screen.resolve(&now, 1, &c2).unwrap();
        let wide = all[1].1.screen.resolve(&now, 1, &c2).unwrap();
        assert_eq!((wide[1].height, &wide[1].signal, wide[1].hdr), (1600, &signal, None));
        assert!(in_place(&wide, &now) && !in_place(&full, &now));

        // Only HDR: size and speed stay.
        let hdr = Screen { hdr: Some(false), ..Screen::default() }.resolve(&now, 1, &c2).unwrap();
        assert_eq!(hdr[1], Monitor { hdr: Some(false), ..now[1].clone() });
        // Another speed needs another timing.
        let slow = Screen { rate: Some(Rate::Exactly(60)), ..Screen::default() }.resolve(&now, 1, &c2).unwrap();
        assert_eq!((slow[1].height, slow[1].hertz(), slow[1].signal.is_open()), (1600, 60, true));

        let error = |screen: Screen| screen.resolve(&now, 1, &c2).unwrap_err().to_string();
        assert!(error(Screen { rate: Some(Rate::Exactly(165)), ..Screen::default() }).contains("165 Hz"));
        assert!(error(Screen { size: Some((800, 600)), ..Screen::default() }).contains("800 × 600"));
        let plain = [Monitor { hdr: None, ..now[1].clone() }];
        assert!(Screen { hdr: Some(true), ..Screen::default() }.resolve(&plain, 0, &c2).is_err());
    }

    #[test]
    fn the_highest_rate_grows_with_the_display() {
        let new = modes(&[(3840, 2160, 120), (3840, 2160, 165), (2560, 1080, 165)]);
        let now = [Monitor { signal: Signal { active: (3840, 2160), ..monitor().signal }, ..monitor() }];
        let (name, setup) = &presets(&new)[0];
        let full = &setup.screen.resolve(&now, 0, &new).unwrap()[0];
        assert_eq!((name.as_str(), full.hertz(), full.signal.is_open()), ("4K at 165 Hz", 165, true));
        // Windows then reports a timing of its own.
        let then = Monitor { hdr: Some(false), signal: Signal { v_sync: (164_900, 1000), pixel_rate: 1, ..full.signal.clone() }, ..full.clone() };
        assert!(in_place(std::slice::from_ref(full), &[then]));
        assert!(presets(&modes(&[(1920, 1080, 60)])).is_empty());
    }

    fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|n| n.to_string()).collect()
    }
    fn rule(program: &str) -> Rule {
        Rule { program: program.into(), title: String::new(), profile: 1 }
    }

    #[test]
    fn a_program_counts_when_it_starts_not_when_it_was_there_already() {
        let mut watch = Watch::default();
        let rules = [rule("Game.exe")];
        assert_eq!(watch.look(&rules, None, &set(&["game.exe"])), None);
        assert_eq!(watch.look(&rules, None, &set(&[])), None);
        assert_eq!(watch.look(&rules, None, &set(&["game.exe", "x.exe"])), Some(Step::Start("game.exe".into())));
        // Its rule was made while it was running.
        let more = [rule("Game.exe"), rule("x.exe")];
        assert_eq!(watch.look(&more, None, &set(&["game.exe", "x.exe"])), None);
    }

    #[test]
    fn a_program_that_starts_itself_again_has_not_ended() {
        let mut watch = Watch::default();
        let rules = [rule("Game.exe")];
        let mut look = |names: &[&str]| watch.look(&rules, Some("Game.exe"), &set(names));
        assert_eq!(look(&["game.exe"]), None);
        for _ in 1..Watch::GONE {
            assert_eq!(look(&[]), None);
        }
        assert_eq!(look(&["game.exe"]), None);
        for _ in 1..Watch::GONE {
            assert_eq!(look(&[]), None);
        }
        assert_eq!(look(&[]), Some(Step::End));
    }

    #[test]
    fn a_launcher_gets_time_to_start_the_game() {
        let mut watch = Watch::default();
        for _ in 1..Watch::NEVER_CAME {
            assert_eq!(watch.look(&[], Some("Game.exe"), &set(&["launcher.exe"])), None);
        }
        assert_eq!(watch.look(&[], Some("Game.exe"), &set(&[])), Some(Step::End));
    }
}
