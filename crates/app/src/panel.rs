//! The settings window.

use std::{collections::BTreeMap, time::{Duration, Instant}};

use anyhow::Result;
use gpui_kit::{
    component::{
        IndexPath,
        input::InputState,
        select::{SelectEvent, SelectState},
        slider::{SliderEvent, SliderState},
    },
    *,
};
use tvlink_core::{
    config::Automation,
    discovery::Found,
    ipc::{NotRunning, Request, Response, Status, call},
    settings::{Kind, SETTINGS, Setting, number},
    transport::{PowerState, SettingValues},
};

mod editor;
mod profiles;
mod view;

use crate::{elevate::install_service, theme, update};
use view::Page;

const POLL: Duration = Duration::from_secs(2);
/// How long a control ignores the TV's reports after being touched, so that it
/// does not jump back while a change is on its way.
const HOLD: Duration = Duration::from_secs(3);
/// How often to look whether the displays were changed elsewhere.
const LOOK: Duration = Duration::from_secs(5);


enum Link {
    Connecting,
    NotRunning,
    Failed(String),
    Ready(Box<Status>),
}

type Choices = SelectState<Vec<SharedString>>;

enum Widget {
    Level(Entity<SliderState>),
    /// The TV's value and our label for each row.
    Choice(Entity<Choices>, Vec<(String, String)>),
}

struct Control {
    setting: &'static Setting,
    widget: Widget,
    /// Whether the widget shows a real value: reported by the TV, or set here.
    known: bool,
    /// Whether the TV itself says what the value is.
    reported: bool,
    held_until: Instant,
}

pub struct Panel {
    page: Page,
    /// Whether advanced settings are unfolded.
    advanced: bool,
    link: Link,
    error: Option<String>,
    controls: Vec<Control>,
    volume: Entity<SliderState>,
    host: Entity<InputState>,
    /// The profile being made or changed.
    editor: Option<editor::Editor>,
    /// Programs to choose from, while choosing one.
    programs: Option<Vec<crate::display::Program>>,
    /// A program picked from its folder, which still needs a profile.
    picked: Option<crate::display::Program>,
    browsing: bool,
    /// When the displays were last looked at.
    looked: Instant,
    /// `None` until a search has finished.
    found: Option<Vec<Found>>,
    searching: bool,
    pairing: bool,
    installing: bool,
    volume_held_until: Instant,
    poll_at: Instant,
    autostart: Option<bool>,
    _subscriptions: Vec<Subscription>,
}

/// Runs a request on a thread of its own, since some take up to a minute.
async fn ask(request: Request) -> Result<Response> {
    let (send, receive) = futures_channel::oneshot::channel();
    std::thread::spawn(move || {
        let _ = send.send(call(&request));
    });
    receive.await?
}

pub fn send_detached(request: Request) {
    std::thread::spawn(move || {
        if let Err(error) = call(&request) {
            eprintln!("{error:#}");
        }
    });
}

impl Panel {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let volume = slider(0, 100, cx);
        let host = cx.new(|cx| InputState::new(window, cx).placeholder("192.168.1.20"));

        let mut subscriptions = vec![
            cx.observe_window_appearance(window, |_, window, cx| {
                theme::apply(window, cx);
            }),
            cx.observe(&update::shared(cx), |_, _, cx| cx.notify()),
            cx.observe(&crate::profiles::shared(cx), |_, _, cx| cx.notify()),
            cx.subscribe(&volume, |this, _, event, cx| {
                this.volume_held_until = Instant::now() + HOLD;
                if let SliderEvent::Release(value) = event {
                    this.send(Request::SetVolume { volume: value.end().round() as u8 }, cx);
                }
                cx.notify();
            }),
        ];
        let mut controls = Vec::new();
        for (i, setting) in SETTINGS.iter().enumerate() {
            let widget = if let Kind::Level { min, max } = setting.kind {
                let state = slider(min, max, cx);
                subscriptions.push(cx.subscribe(&state, move |this, _, event, cx| {
                    let control = &mut this.controls[i];
                    control.held_until = Instant::now() + HOLD;
                    control.known = true;
                    if let SliderEvent::Release(value) = event {
                        this.set(i, (value.end().round() as i64).into(), cx);
                    }
                    cx.notify();
                }));
                Widget::Level(state)
            } else {
                let choices = setting.choices(None);
                let state = cx.new(|cx| Choices::new(labels(&choices), None, window, cx));
                subscriptions.push(cx.subscribe(&state, move |this, state, event, cx| {
                    let SelectEvent::Confirm(Some(_)) = event else { return };
                    let row = state.read(cx).selected_index(cx).map(|ix| ix.row);
                    let Widget::Choice(_, choices) = &this.controls[i].widget else { return };
                    if let Some((value, _)) = row.and_then(|row| choices.get(row)) {
                        this.set(i, value.clone().into(), cx);
                    }
                }));
                Widget::Choice(state, choices)
            };
            controls.push(Control { setting, widget, known: false, reported: false, held_until: Instant::now() });
        }

        crate::profiles::shared(cx).update(cx, |r, cx| r.look_at_display(true, cx));
        cx.spawn_in(window, async move |this, cx| {
            loop {
                let result = ask(Request::Status).await;
                if this.update_in(cx, |this, window, cx| this.apply(result, window, cx)).is_err() {
                    return; // the window was closed
                }
                while this.read_with(cx, |this, _| Instant::now() < this.poll_at).unwrap_or(false) {
                    cx.background_executor().timer(Duration::from_millis(100)).await;
                }
            }
        })
        .detach();

        Self {
            page: Page::Home,
            advanced: false,
            link: Link::Connecting,
            error: None,
            controls,
            volume,
            host,
            editor: None,
            programs: None,
            picked: None,
            browsing: false,
            looked: Instant::now(),
            found: None,
            searching: false,
            pairing: false,
            installing: false,
            volume_held_until: Instant::now(),
            poll_at: Instant::now(),
            autostart: autostart().and_then(|a| a.is_enabled().ok()),
            _subscriptions: subscriptions,
        }
    }

    /// Takes in a status report.
    fn apply(&mut self, result: Result<Response>, window: &mut Window, cx: &mut Context<Self>) {
        self.poll_at = Instant::now() + POLL;
        if self.looked.elapsed() > LOOK {
            self.looked = Instant::now();
            crate::profiles::shared(cx).update(cx, |r, cx| r.look_at_display(false, cx));
        }
        let status = match result {
            Ok(Response::Status(status)) => status,
            Ok(_) => return,
            Err(e) if e.is::<NotRunning>() => {
                self.link = Link::NotRunning;
                return cx.notify();
            }
            Err(e) => {
                self.link = Link::Failed(format!("{e:#}"));
                return cx.notify();
            }
        };
        if status.undo_in.is_some() {
            self.poll_at = Instant::now() + Duration::from_millis(500);
        }
        if let Some(value) = status.state.volume.map(f32::from)
            && Instant::now() >= self.volume_held_until
            && self.volume.read(cx).value().end() != value
        {
            self.volume.update(cx, |s, cx| s.set_value(value, window, cx));
        }
        for control in &mut self.controls {
            let Setting { category, key, .. } = control.setting;
            let find = |from: &BTreeMap<String, SettingValues>| from.get(*category)?.get(*key).cloned();
            let reported = find(&status.state.settings);
            if status.state.power == PowerState::On {
                control.reported = reported.is_some();
            }
            if let Some(value) = reported.or_else(|| find(&status.remembered))
                && Instant::now() >= control.held_until
            {
                control.show(&value, window, cx);
            }
        }
        self.link = Link::Ready(status);
        cx.notify();
    }

    fn send(&mut self, request: Request, cx: &mut Context<Self>) {
        self.error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = ask(request).await;
            let _ = this.update(cx, |this, cx| {
                if let Err(e) = result {
                    this.error = Some(format!("{e:#}"));
                    // Let the control return to what the TV really has.
                    let now = Instant::now();
                    this.volume_held_until = now;
                    this.controls.iter_mut().for_each(|c| c.held_until = now);
                }
                this.poll_at = Instant::now();
                cx.notify();
            });
        })
        .detach();
    }

    /// Sends the value a control was given.
    fn set(&mut self, control: usize, value: serde_json::Value, cx: &mut Context<Self>) {
        let control = &mut self.controls[control];
        control.held_until = Instant::now() + HOLD;
        control.known = true;
        let Setting { category, key, .. } = control.setting;
        let values = BTreeMap::from([(key.to_string(), value)]);
        self.send(Request::SetSettings { category: category.to_string(), values, keep: false }, cx);
    }

    /// After an undo the TV's values count at once, whatever was just touched.
    fn undo(&mut self, cx: &mut Context<Self>) {
        self.controls.iter_mut().for_each(|c| c.held_until = Instant::now());
        self.send(Request::Undo, cx);
    }

    fn set_automation(&mut self, change: impl FnOnce(&mut Automation), cx: &mut Context<Self>) {
        let Link::Ready(status) = &mut self.link else { return };
        change(&mut status.automation);
        let automation = status.automation.clone();
        self.send(Request::SetAutomation(automation), cx);
    }

    fn search(&mut self, cx: &mut Context<Self>) {
        self.searching = true;
        self.error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = ask(Request::Discover).await;
            let _ = this.update(cx, |this, cx| {
                this.searching = false;
                match result {
                    Ok(Response::Discovered(found)) => this.found = Some(found),
                    Ok(_) => {}
                    Err(e) => this.error = Some(format!("{e:#}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn install(&mut self, cx: &mut Context<Self>) {
        self.installing = true;
        self.error = None;
        cx.notify();
        let (send, receive) = futures_channel::oneshot::channel();
        std::thread::spawn(move || {
            let _ = send.send(install_service());
        });
        cx.spawn(async move |this, cx| {
            let result = receive.await;
            let _ = this.update(cx, |this, cx| {
                this.installing = false;
                if let Ok(Err(e)) = result {
                    this.error = Some(format!("{e:#}"));
                }
                this.poll_at = Instant::now();
                cx.notify();
            });
        })
        .detach();
    }

    fn pair(&mut self, host: String, cx: &mut Context<Self>) {
        self.pairing = true;
        self.error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = ask(Request::Pair { host }).await;
            let _ = this.update(cx, |this, cx| {
                this.pairing = false;
                this.error = result.err().map(|e| format!("{e:#}"));
                cx.notify();
            });
        })
        .detach();
    }

}

fn slider(min: i32, max: i32, cx: &mut Context<Panel>) -> Entity<SliderState> {
    let (min, max) = (min as f32, max as f32);
    cx.new(|_| SliderState::new().min(min).max(max).step(1.).default_value(min.max(0.)))
}

fn labels(choices: &[(String, String)]) -> Vec<SharedString> {
    choices.iter().map(|(_, label)| label.clone().into()).collect()
}

impl Control {
    /// Shows a value the TV reported.
    fn show(&mut self, value: &serde_json::Value, window: &mut Window, cx: &mut Context<Panel>) {
        match &mut self.widget {
            Widget::Level(state) => {
                let Some(value) = number(value).map(|n| n as f32) else { return };
                if state.read(cx).value().end() != value {
                    state.update(cx, |s, cx| s.set_value(value, window, cx));
                }
            }
            Widget::Choice(state, choices) => {
                let Some(value) = value.as_str() else { return };
                let new = self.setting.choices(Some(value));
                let row = new.iter().position(|(v, _)| v == value);
                let changed = new != *choices;
                state.update(cx, |s, cx| {
                    if changed {
                        s.set_items(labels(&new), window, cx);
                    }
                    if changed || s.selected_index(cx).map(|ix| ix.row) != row {
                        s.set_selected_index(row.map(IndexPath::new), window, cx);
                    }
                });
                *choices = new;
            }
        }
        self.known = true;
    }

}

pub fn autostart() -> Option<auto_launch::AutoLaunch> {
    if tvlink_core::update::TEST {
        return None; // a test must not change the real entry
    }
    let exe = std::env::current_exe().ok()?;
    let exe = exe.to_str()?;
    // It goes into a command line, and "Program Files" has a space.
    let exe = if cfg!(windows) { format!("\"{exe}\"") } else { exe.to_owned() };
    auto_launch::AutoLaunchBuilder::new()
        .set_app_name("tvlink")
        .set_app_path(&exe)
        .set_use_launch_agent(true)
        .set_args(&["--hidden"])
        .build()
        .ok()
}

/// Someone who blanked the screen cannot see the button that brings it back, so
/// the first key press or mouse movement does.
#[cfg(windows)]
fn unblank_on_input() {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    let last_input = || {
        let mut info = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
        // SAFETY: the size field is set as required.
        unsafe { GetLastInputInfo(&mut info) }.as_bool().then_some(info.dwTime)
    };
    std::thread::spawn(move || {
        // The hand is still leaving the mouse.
        std::thread::sleep(Duration::from_secs(2));
        let start = last_input();
        while last_input() == start {
            std::thread::sleep(Duration::from_millis(100));
        }
        send_detached(Request::Screen { on: true });
    });
}

#[cfg(not(windows))]
fn unblank_on_input() {}
