//! The TV settings the window offers.
//!
//! Names, values and ranges are LG's own, as seen on 2020 to 2026 OLED
//! models. A model may lack some of them.

use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    Picture,
    Game,
}

#[derive(Debug, Clone, Copy)]
pub enum Kind {
    Level { min: i32, max: i32 },
    /// The TV's value, then our label.
    Choice(&'static [(&'static str, &'static str)]),
    /// Choices depend on whether the signal is SDR, HDR or Dolby Vision.
    PictureMode,
}

/// Which values could leave someone unable to see the screen. Those are undone
/// unless confirmed; the text is a viewable value to fall back on when the TV
/// does not say what it had before.
#[derive(Debug, Clone, Copy)]
pub enum Guard {
    None,
    Any(&'static str),
    Below(i64, &'static str),
}

#[derive(Debug)]
pub struct Setting {
    pub group: Group,
    pub category: &'static str,
    pub key: &'static str,
    pub label: &'static str,
    pub kind: Kind,
    pub guard: Guard,
    /// Few people change it, so it is tucked away.
    pub advanced: bool,
}

const OFF_ON: Kind = Kind::Choice(&[("off", "Off"), ("on", "On")]);
const OFF_TO_HIGH: Kind =
    Kind::Choice(&[("off", "Off"), ("low", "Low"), ("medium", "Medium"), ("high", "High")]);
const PERCENT: Kind = Kind::Level { min: 0, max: 100 };

const fn picture(key: &'static str, label: &'static str, kind: Kind) -> Setting {
    Setting { group: Group::Picture, category: "picture", key, label, kind, guard: Guard::None, advanced: false }
}
const fn game(key: &'static str, label: &'static str, kind: Kind) -> Setting {
    Setting { group: Group::Game, category: "other", key, label, kind, guard: Guard::None, advanced: false }
}

impl Setting {
    const fn guarded(mut self, guard: Guard) -> Self {
        self.guard = guard;
        self
    }
    const fn advanced(mut self) -> Self {
        self.advanced = true;
        self
    }
}

pub static SETTINGS: &[Setting] = &[
    picture("pictureMode", "Picture mode", Kind::PictureMode),
    picture("backlight", "OLED brightness", PERCENT).guarded(Guard::Below(10, "50")),
    picture("contrast", "Contrast", PERCENT).guarded(Guard::Below(40, "85")),
    picture("brightness", "Black level", PERCENT).guarded(Guard::Below(35, "50"))
    .advanced(),
    picture("color", "Color", PERCENT),
    picture("sharpness", "Sharpness", Kind::Level { min: 0, max: 50 })
    .advanced(),
    picture("colorTemperature", "Color temperature", Kind::Level { min: -50, max: 50 })
    .advanced(),
    picture(
        "hdrDynamicToneMapping",
        "HDR tone mapping",
        Kind::Choice(&[("on", "On"), ("off", "Off"), ("HGIG", "HGIG")]),
    ),
    picture("peakBrightness", "Peak brightness", OFF_TO_HIGH)
    .advanced(),
    picture(
        "gamma",
        "Gamma",
        Kind::Choice(&[("low", "1.9"), ("medium", "2.2"), ("high1", "2.4"), ("high2", "BT.1886")]),
    )
    .advanced(),
    picture("motionProOLED", "OLED Motion", OFF_TO_HIGH)
    .advanced(),
    picture(
        "energySaving",
        "Energy saving",
        Kind::Choice(&[
            ("off", "Off"),
            ("min", "Minimum"),
            ("med", "Medium"),
            ("max", "Maximum"),
            ("auto", "Auto"),
        ]),
    )
    .guarded(Guard::Any("off"))
    .advanced(),
    game(
        "gameGenre",
        "Game genre",
        Kind::Choice(&[
            ("Standard", "Standard"),
            ("FPS", "FPS"),
            ("RPG", "RPG"),
            ("RTS", "RTS"),
            ("Sports", "Sports"),
            ("USER", "User"),
        ]),
    ),
    game("gameOptimization", "VRR & G-Sync", OFF_ON).guarded(Guard::Any("off")),
    game(
        "freesync",
        "AMD FreeSync",
        Kind::Choice(&[("off", "Off"), ("high", "High"), ("wide", "Wide")]),
    )
    .guarded(Guard::Any("off")),
    game(
        "inputOptimization",
        "Prevent input delay",
        Kind::Choice(&[("auto", "Standard"), ("on", "Boost")]),
    )
    .guarded(Guard::Any("auto")),
    game("blackStabilizer", "Black stabilizer", Kind::Level { min: 0, max: 20 }),
    game("whiteStabilizer", "White stabilizer", Kind::Level { min: 0, max: 20 })
    .advanced(),
    game("lowLevelAdjustment", "Fine tune dark areas", Kind::Level { min: -30, max: 30 })
    .advanced(),
    game(
        "blueLight",
        "Reduce blue light",
        Kind::Choice(&[("off", "Off"), ("level1", "Level 1"), ("level2", "Level 2")]),
    )
    .advanced(),
    game(
        "fpsCounter",
        "FPS counter",
        Kind::Choice(&[
            ("off", "Off"),
            ("topLeft", "Top left"),
            ("topRight", "Top right"),
            ("bottomLeft", "Bottom left"),
            ("bottomRight", "Bottom right"),
        ]),
    ),
    game(
        "crosshair",
        "Crosshair",
        Kind::Choice(&[
            ("off", "Off"),
            ("redCross", "Red cross"),
            ("greenCross", "Green cross"),
            ("redDot", "Red dot"),
            ("greenDot", "Green dot"),
        ]),
    )
    .advanced(),
    game(
        "gameScreenSize",
        "Screen size",
        Kind::Choice(&[("full", "Full"), ("32", "32 inch"), ("27", "27 inch")]),
    )
    .guarded(Guard::Any("full"))
    .advanced(),
    game(
        "gameScreenRatio",
        "Aspect ratio",
        Kind::Choice(&[("16:9", "16:9"), ("21:9", "21:9"), ("32:9", "32:9")]),
    )
    .guarded(Guard::Any("16:9"))
    .advanced(),
    game(
        "gameScreenPosition",
        "Screen position",
        Kind::Choice(&[("top", "Top"), ("middle", "Middle"), ("bottom", "Bottom")]),
    )
    .guarded(Guard::Any("middle"))
    .advanced(),
];

const SDR: &[(&str, &str)] = &[
    ("expert1", "ISF Expert (bright)"),
    ("expert2", "ISF Expert (dark)"),
    ("filmMaker", "Filmmaker"),
    ("cinema", "Cinema"),
    ("game", "Game Optimizer"),
    ("normal", "Standard"),
    ("vivid", "Vivid"),
    ("eco", "Eco"),
    ("sports", "Sports"),
];
const HDR: &[(&str, &str)] = &[
    ("hdrCinema", "HDR Cinema"),
    ("hdrCinemaBright", "HDR Cinema Home"),
    ("hdrFilmMaker", "HDR Filmmaker"),
    ("hdrGame", "HDR Game Optimizer"),
    ("hdrStandard", "HDR Standard"),
    ("hdrVivid", "HDR Vivid"),
];
const DOLBY: &[(&str, &str)] = &[
    ("dolbyHdrCinema", "Dolby Vision Cinema"),
    ("dolbyHdrCinemaBright", "Dolby Vision Cinema Home"),
    ("dolbyHdrGame", "Dolby Vision Game"),
    ("dolbyHdrStandard", "Dolby Vision Standard"),
    ("dolbyHdrVivid", "Dolby Vision Vivid"),
];

impl Setting {
    /// Value and label of each choice, including `current` if it is a new one.
    pub fn choices(&self, current: Option<&str>) -> Vec<(String, String)> {
        let known = match (self.kind, current) {
            (Kind::Level { .. }, _) => return Vec::new(),
            (Kind::Choice(choices), _) => choices,
            (Kind::PictureMode, Some(c)) if c.starts_with("dolby") => DOLBY,
            (Kind::PictureMode, Some(c)) if c.starts_with("hdr") => HDR,
            (Kind::PictureMode, _) => SDR,
        };
        let mut all: Vec<_> = known.iter().map(|(v, l)| (v.to_string(), l.to_string())).collect();
        if let Some(c) = current.filter(|c| !known.iter().any(|(v, _)| v == c)) {
            all.push((c.to_owned(), c.to_owned()));
        }
        all
    }
}

/// Settings arrive as numbers or as strings, depending on the firmware.
pub fn number(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| v.as_str()?.parse().ok())
}

pub fn find(category: &str, key: &str) -> Option<&'static Setting> {
    SETTINGS.iter().find(|s| s.category == category && s.key == key)
}

/// Whether a change needs confirming. A setting we know nothing about does.
pub fn is_risky(category: &str, key: &str, value: &Value) -> bool {
    match find(category, key).map(|s| s.guard) {
        Some(Guard::None) => false,
        Some(Guard::Any(_)) | None => true,
        Some(Guard::Below(limit, _)) => number(value).is_none_or(|n| n < limit),
    }
}

/// A value the screen is sure to be visible with.
pub fn fallback(category: &str, key: &str) -> Option<Value> {
    let setting = find(category, key)?;
    let (Guard::Any(text) | Guard::Below(_, text)) = setting.guard else { return None };
    Some(match setting.kind {
        Kind::Level { .. } => text.parse::<i64>().ok()?.into(),
        _ => text.into(),
    })
}

pub fn same(a: &Value, b: &Value) -> bool {
    a == b || (number(a).is_some() && number(a) == number(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_follow_the_signal_and_unknown_values_are_kept() {
        let mode = &SETTINGS[0];
        assert!(mode.choices(Some("hdrGame")).iter().all(|(v, _)| v.starts_with("hdr")));
        assert!(mode.choices(Some("dolbyHdrGame")).iter().all(|(v, _)| v.starts_with("dolby")));
        assert_eq!(mode.choices(Some("personalized")).last().unwrap().0, "personalized");
        assert_eq!(mode.choices(None).len(), SDR.len());
    }

    #[test]
    fn only_changes_that_could_hide_the_screen_are_risky() {
        assert!(is_risky("other", "gameOptimization", &"on".into()));
        assert!(is_risky("picture", "contrast", &5.into()));
        assert!(!is_risky("picture", "contrast", &"80".into()));
        assert!(!is_risky("other", "blackStabilizer", &0.into()));
        assert!(is_risky("other", "somethingNew", &1.into()));
        for s in SETTINGS.iter().filter(|s| !matches!(s.guard, Guard::None)) {
            assert!(fallback(s.category, s.key).is_some(), "{}", s.key);
        }
    }

    #[test]
    fn keys_are_unique() {
        let mut keys: Vec<_> = SETTINGS.iter().map(|s| (s.category, s.key)).collect();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), SETTINGS.len());
    }
}
