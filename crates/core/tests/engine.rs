//! The engine and webOS client against a fake TV.

mod common;

use std::{sync::Arc, time::{Duration, Instant}};

use common::{Shared, Tv};
use serde_json::json;
use tvlink_core::{
    config::{Automation, Config},
    engine::Engine,
    ipc::{Request, Response, Status},
    transport::PowerState,
};
use tvlink_power::PowerEvent;

const LIMIT: Duration = Duration::from_millis(1800);

struct Rig {
    engine: Arc<Engine>,
    tv: Shared,
    dir: tempfile::TempDir,
    addr: std::net::SocketAddr,
}

impl Rig {
    async fn unpaired(tv: Tv) -> Self {
        let (addr, tv) = common::start("127.0.0.1:0", tv).await;
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::new(dir.path().join("config.toml")).unwrap();
        Self { engine, tv, dir, addr }
    }
    async fn paired(tv: Tv) -> Self {
        let rig = Self::unpaired(tv).await;
        rig.ok(Request::Pair { host: rig.addr.to_string() }).await;
        rig.tv.lock().unwrap().log.clear();
        rig
    }
    async fn ok(&self, request: Request) {
        let response = self.engine.handle(request).await;
        assert!(matches!(response, Response::Done), "{response:?}");
    }
    async fn err(&self, request: Request) -> String {
        match self.engine.handle(request).await {
            Response::Error(e) => e,
            other => panic!("expected an error, got {other:?}"),
        }
    }
    async fn status(&self) -> Status {
        match self.engine.handle(Request::Status).await {
            Response::Status(s) => *s,
            other => panic!("{other:?}"),
        }
    }
    async fn automation(&self, change: impl FnOnce(&mut Automation)) {
        let mut a = Automation::default();
        change(&mut a);
        self.ok(Request::SetAutomation(a)).await;
    }
    fn power(&self) -> String {
        self.tv.lock().unwrap().power.clone()
    }
}

#[tokio::test]
async fn pairing_stores_key_and_macs_and_enables_wake() {
    let rig = Rig::unpaired(Tv::default()).await;
    rig.ok(Request::Pair { host: rig.addr.to_string() }).await;
    let tv = Config::load(&rig.dir.path().join("config.toml")).unwrap().tv.unwrap();
    assert_eq!(tv.client_key.as_deref(), Some(common::KEY));
    assert_eq!(tv.macs, ["a8:23:fe:00:00:01", "a8:23:fe:00:00:02"]);
    assert_eq!(tv.name, "LG OLED42C2PUA");
    assert!(!tv.secure);
    assert_eq!(rig.tv.lock().unwrap().network["wolwowlOnOff"], "true");
    let status = serde_json::to_string(&rig.status().await).unwrap();
    assert!(!status.contains(common::KEY), "the key must stay in the daemon");
}

#[tokio::test]
async fn declined_pairing_is_reported_and_not_saved() {
    let rig = Rig::unpaired(Tv { decline: true, ..Tv::default() }).await;
    let e = rig.err(Request::Pair { host: rig.addr.to_string() }).await;
    assert!(e.contains("denied"), "{e}");
    assert!(rig.status().await.tv.is_none());
}

#[tokio::test]
async fn reads_and_changes_everything() {
    let rig = Rig::paired(Tv::default()).await;
    let s = rig.status().await.state;
    assert_eq!((s.power, s.volume, s.muted), (PowerState::On, Some(12), Some(false)));
    assert_eq!((s.input.as_deref(), s.inputs.len()), (Some("HDMI_1"), 3));
    let p = &s.settings["picture"];
    assert_eq!((&p["backlight"], &p["contrast"], &p["pictureMode"]), (&json!("50"), &json!(85), &json!("expert1")));

    rig.ok(Request::SetVolume { volume: 30 }).await;
    rig.ok(Request::SetMute { mute: true }).await;
    rig.ok(Request::SetInput { id: "HDMI_2".into(), keep: false }).await;
    let values = [("backlight".to_owned(), json!(20)), ("pictureMode".to_owned(), json!("game"))];
    rig.ok(Request::SetSettings { category: "picture".into(), values: values.into(), keep: true }).await;
    let s = rig.status().await.state;
    assert_eq!((s.volume, s.muted, s.input.as_deref()), (Some(30), Some(true), Some("HDMI_2")));
    let p = &s.settings["picture"];
    assert_eq!((&p["backlight"], &p["pictureMode"]), (&json!(20), &json!("game")));
}

#[tokio::test]
async fn game_settings_can_be_read_and_changed() {
    let rig = Rig::paired(Tv::default()).await;
    let set = |k: &str, v| Request::SetSettings { category: "other".into(), values: [(k.to_owned(), v)].into(), keep: false };
    rig.ok(set("blackStabilizer", json!(17))).await;
    rig.ok(set("lowLevelAdjustment", json!(-4))).await;
    rig.ok(set("gameGenre", json!("FPS"))).await;
    let s = rig.status().await.state;
    let g = &s.settings["other"];
    assert_eq!((&g["blackStabilizer"], &g["lowLevelAdjustment"], &g["gameGenre"]), (&json!(17), &json!(-4), &json!("FPS")));
}

#[tokio::test]
async fn withheld_settings_do_not_hide_the_rest_and_can_still_be_changed() {
    let rig = Rig::paired(Tv { withheld: vec!["pictureMode", "crosshair"], ..Tv::default() }).await;
    let s = rig.status().await.state;
    assert!(!s.settings["picture"].contains_key("pictureMode"));
    assert_eq!(s.settings["picture"]["contrast"], 85);
    assert_eq!(s.settings["other"]["blackStabilizer"], 13);
    let values = [("crosshair".to_owned(), json!("redDot"))];
    rig.ok(Request::SetSettings { category: "other".into(), values: values.into(), keep: true }).await;
    assert_eq!(rig.tv.lock().unwrap().other["crosshair"], "redDot");
    // Learned once, not probed again on every poll.
    rig.tv.lock().unwrap().log.clear();
    rig.status().await;
    let reads = rig.tv.lock().unwrap().log.iter().filter(|u| u.ends_with("getSystemSettings")).count();
    assert_eq!(reads, 2);
}

#[tokio::test]
async fn a_setting_that_does_not_stick_is_an_error() {
    let rig = Rig::paired(Tv { stubborn: true, ..Tv::default() }).await;
    let e = rig.err(Request::SetSettings { category: "picture".into(), values: [("backlight".to_owned(), json!(1))].into(), keep: true }).await;
    assert!(e.contains("did not change"), "{e}");
}

#[tokio::test]
async fn sleep_turns_off_and_wake_turns_on() {
    let rig = Rig::paired(Tv::default()).await;
    let started = Instant::now();
    rig.engine.on_power(PowerEvent::Sleep, LIMIT).await;
    assert!(started.elapsed() < Duration::from_millis(500), "{:?}", started.elapsed());
    assert_eq!(rig.power(), "Active Standby");
    rig.engine.on_power(PowerEvent::Wake, Duration::MAX).await;
    assert_eq!(rig.power(), "Active");
}

#[tokio::test]
async fn off_never_toggles_a_tv_in_standby_and_on_never_toggles_one_that_is_on() {
    let rig = Rig::paired(Tv { power: "Active Standby".into(), ..Tv::default() }).await;
    rig.engine.on_power(PowerEvent::Shutdown, LIMIT).await;
    assert_eq!(rig.power(), "Active Standby");
    rig.tv.lock().unwrap().power = "Active".into();
    rig.engine.on_power(PowerEvent::Start, Duration::MAX).await;
    assert_eq!(rig.power(), "Active");
    assert!(!rig.tv.lock().unwrap().log.iter().any(|u| u == "system/turnOff"));
}

#[tokio::test]
async fn restart_leaves_the_tv_on_unless_asked() {
    let rig = Rig::paired(Tv::default()).await;
    rig.engine.on_power(PowerEvent::Restart, LIMIT).await;
    assert_eq!(rig.power(), "Active");
    rig.automation(|a| a.off_at_restart = true).await;
    rig.engine.on_power(PowerEvent::Restart, LIMIT).await;
    assert_eq!(rig.power(), "Active Standby");
}

#[tokio::test]
async fn automation_spares_a_tv_showing_another_input_but_the_button_does_not() {
    let rig = Rig::paired(Tv { app: "netflix".into(), ..Tv::default() }).await;
    rig.automation(|a| a.pc_input = Some("HDMI_1".into())).await;
    rig.engine.on_power(PowerEvent::Sleep, LIMIT).await;
    assert_eq!(rig.power(), "Active");
    rig.ok(Request::PowerOff).await;
    assert_eq!(rig.power(), "Active Standby");
}

#[tokio::test]
async fn waking_can_select_the_pc_input() {
    let tv = Tv { power: "Active Standby".into(), app: "netflix".into(), ..Tv::default() };
    let rig = Rig::paired(tv).await;
    rig.automation(|a| (a.pc_input, a.select_pc_input) = (Some("HDMI_2".into()), true)).await;
    rig.engine.on_power(PowerEvent::Wake, Duration::MAX).await;
    assert_eq!(rig.tv.lock().unwrap().app, "com.webos.app.hdmi2");
}

#[tokio::test]
async fn display_off_blanks_and_display_on_only_undoes_that() {
    let rig = Rig::paired(Tv::default()).await;
    rig.engine.on_power(PowerEvent::DisplayOff, LIMIT).await;
    assert_eq!(rig.power(), "Active", "off by default");
    rig.automation(|a| a.blank_with_display = true).await;
    rig.engine.on_power(PowerEvent::DisplayOff, LIMIT).await;
    assert_eq!(rig.power(), "Screen Off");
    rig.engine.on_power(PowerEvent::DisplayOn, LIMIT).await;
    assert_eq!(rig.power(), "Active");
    rig.ok(Request::Screen { on: false }).await;
    rig.engine.on_power(PowerEvent::DisplayOn, LIMIT).await;
    assert_eq!(rig.power(), "Screen Off", "blanked by hand stays blanked");
}

#[tokio::test]
async fn a_tv_that_turned_itself_off_comes_back_with_the_display() {
    for (blank, wanted, after) in [(false, true, "Active"), (true, true, "Active"), (false, false, "Active Standby")] {
        let rig = Rig::paired(Tv::default()).await;
        rig.automation(|a| (a.blank_with_display, a.on_at_wake) = (blank, wanted)).await;
        rig.engine.on_power(PowerEvent::DisplayOff, LIMIT).await;
        rig.tv.lock().unwrap().power = "Active Standby".into();
        rig.engine.on_power(PowerEvent::DisplayOn, LIMIT).await;
        assert_eq!(rig.power(), after, "blank {blank}, wanted {wanted}");
    }
}

#[tokio::test]
async fn the_display_only_wakes_a_tv_that_was_showing_the_pc() {
    // Off already.
    let rig = Rig::paired(Tv { power: "Active Standby".into(), ..Tv::default() }).await;
    rig.engine.on_power(PowerEvent::DisplayOff, LIMIT).await;
    rig.engine.on_power(PowerEvent::DisplayOn, LIMIT).await;
    assert_eq!(rig.power(), "Active Standby");

    // Showing something else.
    let rig = Rig::paired(Tv { app: "netflix".into(), ..Tv::default() }).await;
    rig.automation(|a| a.pc_input = Some("HDMI_1".into())).await;
    rig.engine.on_power(PowerEvent::DisplayOff, LIMIT).await;
    rig.tv.lock().unwrap().power = "Active Standby".into();
    rig.engine.on_power(PowerEvent::DisplayOn, LIMIT).await;
    assert_eq!(rig.power(), "Active Standby");

    // Turned off by hand in the meantime.
    let rig = Rig::paired(Tv::default()).await;
    rig.engine.on_power(PowerEvent::DisplayOff, LIMIT).await;
    rig.ok(Request::PowerOff).await;
    rig.engine.on_power(PowerEvent::DisplayOn, LIMIT).await;
    assert_eq!(rig.power(), "Active Standby");
}

#[tokio::test]
async fn a_tv_that_stayed_on_keeps_its_input_when_the_display_returns() {
    let rig = Rig::paired(Tv::default()).await;
    rig.automation(|a| (a.pc_input, a.select_pc_input) = (Some("HDMI_1".into()), true)).await;
    rig.engine.on_power(PowerEvent::DisplayOff, LIMIT).await;
    rig.tv.lock().unwrap().app = "netflix".into();
    rig.engine.on_power(PowerEvent::DisplayOn, LIMIT).await;
    assert_eq!(rig.power(), "Active");
    assert_eq!(rig.tv.lock().unwrap().app, "netflix");
}

#[tokio::test]
async fn the_display_returning_for_remote_use_leaves_the_tv_off_until_the_end() {
    let rig = Rig::paired(Tv::default()).await;
    rig.automation(|a| a.off_while_remote = true).await;
    rig.engine.on_power(PowerEvent::DisplayOff, LIMIT).await;
    rig.tv.lock().unwrap().power = "Active Standby".into();
    rig.engine.on_power(PowerEvent::RemoteStart, LIMIT).await;
    rig.engine.on_power(PowerEvent::DisplayOn, LIMIT).await;
    assert_eq!(rig.power(), "Active Standby");
    rig.engine.on_power(PowerEvent::RemoteEnd, LIMIT).await;
    assert_eq!(rig.power(), "Active");
}

#[tokio::test]
async fn the_tv_is_off_while_the_pc_is_used_remotely() {
    let rig = Rig::paired(Tv::default()).await;
    rig.engine.on_power(PowerEvent::RemoteStart, LIMIT).await;
    assert_eq!(rig.power(), "Active", "off by default");
    rig.engine.on_power(PowerEvent::RemoteEnd, LIMIT).await;

    rig.automation(|a| a.off_while_remote = true).await;
    rig.engine.on_power(PowerEvent::RemoteStart, LIMIT).await;
    assert_eq!(rig.power(), "Active Standby");
    rig.engine.on_power(PowerEvent::RemoteEnd, LIMIT).await;
    assert_eq!(rig.power(), "Active");

    // Already off: nobody asked for it to come on.
    rig.ok(Request::PowerOff).await;
    rig.engine.on_power(PowerEvent::RemoteStart, LIMIT).await;
    rig.engine.on_power(PowerEvent::RemoteEnd, LIMIT).await;
    assert_eq!(rig.power(), "Active Standby");
}

#[tokio::test]
async fn waking_the_pc_remotely_leaves_the_tv_off_until_the_end() {
    let rig = Rig::paired(Tv::default()).await;
    rig.automation(|a| a.off_while_remote = true).await;
    rig.engine.on_power(PowerEvent::Sleep, LIMIT).await;
    // Noticed before the wake.
    rig.engine.on_power(PowerEvent::RemoteStart, LIMIT).await;
    rig.engine.on_power(PowerEvent::Wake, Duration::MAX).await;
    assert_eq!(rig.power(), "Active Standby");
    // Sleeping in the middle of it leaves nothing to bring back.
    rig.engine.on_power(PowerEvent::Sleep, LIMIT).await;
    rig.engine.on_power(PowerEvent::RemoteEnd, LIMIT).await;
    assert_eq!(rig.power(), "Active Standby");

    // Noticed while the TV is still starting.
    let engine = rig.engine.clone();
    let wake = tokio::spawn(async move { engine.on_power(PowerEvent::Wake, Duration::MAX).await });
    tokio::time::sleep(Duration::from_millis(20)).await;
    rig.engine.on_power(PowerEvent::RemoteStart, LIMIT).await;
    wake.await.unwrap();
    assert_eq!(rig.power(), "Active Standby");
    rig.engine.on_power(PowerEvent::RemoteEnd, LIMIT).await;
    assert_eq!(rig.power(), "Active");
}

#[tokio::test]
async fn a_choice_made_by_hand_outlasts_remote_use() {
    let rig = Rig::paired(Tv::default()).await;
    rig.automation(|a| a.off_while_remote = true).await;
    rig.engine.on_power(PowerEvent::RemoteStart, LIMIT).await;
    rig.ok(Request::PowerOn).await;
    assert_eq!(rig.power(), "Active");
    rig.ok(Request::PowerOff).await;
    rig.engine.on_power(PowerEvent::RemoteEnd, LIMIT).await;
    assert_eq!(rig.power(), "Active Standby");
}

#[tokio::test]
async fn a_forgotten_pairing_prompts_once_not_forever() {
    let rig = Rig::paired(Tv { forgetful: true, ..Tv::default() }).await;
    let before = rig.tv.lock().unwrap().registrations;
    for _ in 0..3 {
        assert!(rig.status().await.needs_pairing);
    }
    assert_eq!(rig.tv.lock().unwrap().registrations, before + 1);
}

#[tokio::test]
async fn powering_off_cancels_a_wake_in_progress() {
    let rig = Rig::paired(Tv { power: "Suspend".into(), ..Tv::default() }).await;
    let engine = rig.engine.clone();
    let wake = tokio::spawn(async move { engine.handle(Request::PowerOn).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(rig.status().await.activity.as_deref(), Some("Turning on"));
    rig.engine.on_power(PowerEvent::Sleep, LIMIT).await;
    let response = tokio::time::timeout(Duration::from_secs(1), wake).await.unwrap().unwrap();
    assert!(matches!(response, Response::Error(e) if e.contains("cancelled")));
    assert!(rig.status().await.activity.is_none());
}

#[tokio::test]
async fn an_unreachable_tv_does_not_hold_up_sleep_or_status() {
    let rig = Rig::unpaired(Tv::default()).await;
    let config = "[tv]\nhost = \"192.0.2.1\"\nclient_key = \"k\"\nmacs = []\n";
    let path = rig.dir.path().join("dead.toml");
    std::fs::write(&path, config).unwrap();
    let engine = Engine::new(path).unwrap();
    let started = Instant::now();
    engine.on_power(PowerEvent::Sleep, LIMIT).await;
    assert!(started.elapsed() < Duration::from_millis(2000), "{:?}", started.elapsed());
    let Response::Status(s) = engine.handle(Request::Status).await else { panic!() };
    assert_eq!(s.state.power, PowerState::Unreachable);
}

#[tokio::test]
async fn other_categories_reach_the_tv_and_unpaired_requests_say_so() {
    let rig = Rig::unpaired(Tv::default()).await;
    assert!(rig.err(Request::SetVolume { volume: 1 }).await.contains("no TV is paired"));
    rig.ok(Request::Pair { host: rig.addr.to_string() }).await;
    let values = [("wolwowlOnOff".to_owned(), json!("false"))];
    let request = Request::SetSettings { category: "network".into(), values: values.into(), keep: true };
    rig.ok(request).await;
    assert_eq!(rig.tv.lock().unwrap().network["wolwowlOnOff"], "false");
}

#[tokio::test]
async fn bad_macs_are_refused() {
    let rig = Rig::paired(Tv::default()).await;
    assert!(rig.err(Request::SetMacs { macs: vec!["nope".into()] }).await.contains("MAC"));
}

fn risky(value: &str) -> Request {
    let values = [("gameOptimization".to_owned(), json!(value))];
    Request::SetSettings { category: "other".into(), values: values.into(), keep: false }
}

impl Rig {
    fn vrr(&self) -> String {
        self.tv.lock().unwrap().other["gameOptimization"].as_str().unwrap().to_owned()
    }
    fn saved(&self) -> Config {
        Config::load(&self.dir.path().join("config.toml")).unwrap()
    }
    /// Until `done`, for at most three seconds.
    async fn wait(&self, done: impl Fn(&Tv) -> bool) {
        for _ in 0..60 {
            if done(&self.tv.lock().unwrap()) {
                // Let the engine finish its own side as well.
                return tokio::time::sleep(Duration::from_millis(400)).await;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("still {:?}", self.tv.lock().unwrap());
    }
}

#[tokio::test]
async fn unconfirmed_changes_are_undone_by_themselves() {
    let rig = Rig::paired(Tv::default()).await;
    rig.ok(risky("off")).await;
    assert_eq!(rig.vrr(), "off");
    let left = rig.status().await.undo_in.unwrap();
    assert!((13..=15).contains(&left), "{left}");
    tokio::time::sleep(Duration::from_secs(12)).await;
    assert_eq!(rig.vrr(), "off", "too early");
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(rig.vrr(), "on");
    assert_eq!(rig.status().await.undo_in, None);
    assert_eq!(rig.saved().undo, None);
}

#[tokio::test]
async fn confirmed_changes_stay() {
    let rig = Rig::paired(Tv::default()).await;
    rig.ok(risky("off")).await;
    rig.ok(Request::Keep).await;
    assert_eq!((rig.status().await.undo_in, rig.saved().undo), (None, None));
    rig.ok(Request::Undo).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(rig.vrr(), "off");
}

#[tokio::test]
async fn a_series_of_changes_is_undone_to_before_the_first() {
    let rig = Rig::paired(Tv::default()).await;
    let contrast = |v| Request::SetSettings {
        category: "picture".into(),
        values: [("contrast".to_owned(), json!(v))].into(),
        keep: false,
    };
    rig.ok(contrast(10)).await;
    rig.ok(contrast(5)).await;
    rig.ok(risky("off")).await;
    rig.ok(Request::SetInput { id: "HDMI_2".into(), keep: false }).await;
    rig.ok(Request::Undo).await;
    rig.wait(|tv| tv.app == "com.webos.app.hdmi1").await;
    assert_eq!(rig.vrr(), "on");
    assert_eq!(rig.tv.lock().unwrap().picture["contrast"], 85);
}

#[tokio::test]
async fn harmless_changes_need_no_confirmation() {
    let rig = Rig::paired(Tv::default()).await;
    rig.automation(|a| a.pc_input = Some("HDMI_1".into())).await;
    rig.ok(risky("on")).await; // already on
    rig.ok(Request::SetInput { id: "HDMI_1".into(), keep: false }).await;
    assert_eq!(rig.status().await.undo_in, None);
    // Coming back to this PC settles a switch away from it.
    rig.ok(Request::SetInput { id: "HDMI_2".into(), keep: false }).await;
    assert!(rig.status().await.undo_in.is_some());
    rig.ok(Request::SetInput { id: "HDMI_1".into(), keep: false }).await;
    assert_eq!(rig.status().await.undo_in, None);
}

#[tokio::test]
async fn a_reset_pc_undoes_the_change_when_it_is_back() {
    let rig = Rig::paired(Tv::default()).await;
    rig.ok(risky("off")).await;
    // A second engine on the same files stands in for the restarted service.
    let engine = Engine::new(rig.dir.path().join("config.toml")).unwrap();
    tokio::spawn(async move { engine.keep_connected().await });
    rig.wait(|tv| tv.other["gameOptimization"] == "on").await;
    assert_eq!(rig.saved().undo, None);
}

#[tokio::test]
async fn a_withheld_value_is_undone_to_a_viewable_one_or_not_risked() {
    let rig = Rig::paired(Tv { withheld: vec!["gameOptimization", "mystery"], ..Tv::default() }).await;
    rig.ok(risky("on")).await;
    rig.ok(Request::Undo).await;
    rig.wait(|tv| tv.other["gameOptimization"] == "off").await;
    let values = [("mystery".to_owned(), json!(1))];
    let request = Request::SetSettings { category: "other".into(), values: values.into(), keep: false };
    assert!(rig.err(request).await.contains("--keep"));
    assert!(!rig.tv.lock().unwrap().other.contains_key("mystery"));
}

#[tokio::test]
async fn settings_the_tv_hides_are_remembered() {
    let rig = Rig::paired(Tv { withheld: vec!["gameOptimization"], ..Tv::default() }).await;
    let remembered = async || rig.status().await.remembered.get("other").cloned().unwrap_or_default();
    assert!(remembered().await.is_empty());
    rig.ok(risky("on")).await;
    rig.ok(Request::Keep).await;
    assert_eq!(remembered().await["gameOptimization"], "on");
    // An undo goes back to what was last set, not to the safe value, and is noted too.
    rig.ok(risky("off")).await;
    assert_eq!(remembered().await["gameOptimization"], "off");
    rig.ok(Request::Undo).await;
    rig.wait(|tv| tv.other["gameOptimization"] == "on").await;
    assert_eq!(remembered().await["gameOptimization"], "on");
    // What the TV does report is not second-guessed.
    let values = [("blackStabilizer".to_owned(), json!(9))];
    rig.ok(Request::SetSettings { category: "other".into(), values: values.into(), keep: false }).await;
    assert!(!remembered().await.contains_key("blackStabilizer"));
    rig.ok(Request::Forget).await;
    assert!(remembered().await.is_empty());
}

#[test]
fn an_older_service_can_still_be_understood() {
    let old = r#"{"tv":null,"needs_pairing":false,"activity":null,"undo_in":null,
        "state":{"power":"On","input":null,"inputs":[],"volume":1,"muted":false,"settings":{}},
        "automation":{"on_at_start":true}}"#;
    let status: tvlink_core::ipc::Status = serde_json::from_str(old).unwrap();
    assert_eq!((status.version.as_str(), status.state.volume), ("", Some(1)));
}
