//! How the window looks.

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme, Disableable, Icon, Sizable, TitleBar, WindowExt,
        alert::Alert,
        button::{Button, ButtonVariant, ButtonVariants},
        h_flex,
        input::Input,
        select::Select,
        slider::Slider,
        switch::Switch,
        tooltip::Tooltip,
        v_flex,
    },
    prelude::FluentBuilder,
};
use tvlink_core::{
    config::Automation,
    ipc::{Request, Status},
    settings::Group,
    update::{Every, Track, VERSION, is_nightly},
};

use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Home,
    Picture,
    Game,
    Profiles,
    Automation,
    Settings,
}

const PAGES: [(Page, &str, IconName); 6] = [
    (Page::Home, "Home", IconName::House),
    (Page::Picture, "Picture", IconName::SlidersHorizontal),
    (Page::Game, "Game Optimizer", IconName::Gamepad2),
    (Page::Profiles, "Profiles", IconName::Layers),
    (Page::Automation, "Follow this PC", IconName::Zap),
    (Page::Settings, "Settings", IconName::Settings),
];
/// The width every control lines up to.
pub(super) const CONTROL: Pixels = px(270.);

impl Panel {
    fn not_running(&self, cx: &mut Context<Self>) -> Div {
        let text = if cfg!(windows) {
            "It keeps the connection to the TV and notices when this PC sleeps or shuts down. \
             Windows will ask for administrator rights once."
        } else {
            "See the README for how to start it."
        };
        welcome(IconName::Plug, "The tvlink service is not running", text, cx).when(cfg!(windows), |s| {
            s.child(Button::new("install")
                    .primary()
                    .label(if self.installing { "Installing…" } else { "Install service…" })
                    .loading(self.installing)
                    .on_click(cx.listener(|this, _, _, cx| this.install(cx))),
            )
        })
    }

    fn setup(&self, again: bool, cx: &mut Context<Self>) -> Div {
        if self.pairing {
            return welcome(IconName::Tv, "Look at your TV", "Accept the request there with its remote.", cx);
        }
        let title = if again { "Pair again" } else { "Connect your TV" };
        let mut s = welcome(IconName::Tv, title, "It must be on, and on the same network as this PC.", cx).child(
            Button::new("search").primary().label("Find TVs").loading(self.searching).on_click(
                cx.listener(|this, _, _, cx| this.search(cx)),
            ),
        );
        match self.found.as_deref() {
            Some([]) => s = s.child(muted("No LG TV answered. You can enter its address below.", cx)),
            Some(found) => {
                let mut rows = Vec::new();
                for (i, tv) in found.iter().enumerate() {
                    let host = tv.host.clone();
                    rows.push(
                        row(
                            v_flex().child(tv.name.clone()).child(muted(tv.host.clone(), cx)),
                            Button::new(("pair", i)).small().primary().label("Pair").on_click(
                                cx.listener(move |this, _, _, cx| this.pair(host.clone(), cx)),
                            ),
                        )
                        .into_any_element(),
                    );
                }
                s = s.child(card(rows, cx));
            }
            None => {}
        }
        s.child(
            h_flex().w(px(340.)).gap_2().child(Input::new(&self.host)).child(
                Button::new("pair-host").label("Pair").on_click(cx.listener(|this, _, _, cx| {
                    let host = this.host.read(cx).value().to_string();
                    this.pair(host, cx);
                })),
            ),
        )
    }

    fn sidebar(&self, status: &Status, cx: &mut Context<Self>) -> Div {
        let power = status.state.power;
        let (dot, text) = match (&status.activity, power) {
            (Some(activity), _) => (cx.theme().warning, format!("{activity}…")),
            (_, PowerState::On) => (cx.theme().success, "On".into()),
            (_, PowerState::ScreenOff) => (cx.theme().warning, "Screen blanked".into()),
            (_, PowerState::Standby) => (cx.theme().muted_foreground, "Standby".into()),
            (_, PowerState::Unreachable) => (cx.theme().muted_foreground, "Off or unreachable".into()),
        };
        let name = status.tv.as_ref().map(|tv| tv.name.clone()).unwrap_or_default();
        let mut nav = v_flex().gap_1();
        for (i, (page, label, icon)) in PAGES.into_iter().enumerate() {
            if page == Page::Profiles && !crate::profiles::SUPPORTED {
                continue;
            }
            let current = self.page == page;
            nav = nav.child(
                Button::new(("page", i))
                    .ghost()
                    .w_full()
                    .h(px(36.))
                    .px_3()
                    .justify_start()
                    .text_color(if current { cx.theme().foreground } else { cx.theme().muted_foreground })
                    .when(current, |b| b.bg(cx.theme().accent))
                    .child(
                        h_flex()
                            .w(px(164.))
                            .gap_3()
                            .child(
                                Icon::new(icon)
                                    .size_4()
                                    .when(current, |icon| icon.text_color(cx.theme().primary)),
                            )
                            .child(label),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.page = page;
                        if matches!(page, Page::Home | Page::Profiles) {
                            crate::profiles::shared(cx).update(cx, |r, cx| r.look_at_display(true, cx));
                        }
                        cx.notify();
                    })),
            );
        }
        let lit = matches!(power, PowerState::On | PowerState::ScreenOff);
        let button = Button::new("power").w_full().h(px(36.)).icon(Icon::new(IconName::Power));
        v_flex()
            .w(px(212.))
            .flex_none()
            .h_full()
            .p_3()
            .gap_4()
            .child(
                v_flex()
                    .px_3()
                    .gap_1()
                    .child(div().font_weight(FontWeight::SEMIBOLD).truncate().child(name))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().size_2().flex_none().rounded_full().bg(dot))
                            .child(muted(text, cx)),
                    ),
            )
            .child(nav)
            .child(div().flex_1())
            .child(if lit {
                button.label("Turn off").on_click(cx.listener(|_, _, window, cx| confirm_off(window, cx)))
            } else {
                button
                    .primary()
                    .label("Turn on")
                    .on_click(cx.listener(|this, _, _, cx| this.send(Request::PowerOn, cx)))
            })
    }

    fn home(&self, status: &Status, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let state = &status.state;
        let on = state.power == PowerState::On;
        let blanked = state.power == PowerState::ScreenOff;
        if !on && !blanked {
            let (title, text) = match &status.activity {
                Some(activity) => (format!("{activity}…"), "This can take a few seconds."),
                None => ("Your TV is off".to_owned(), "Turn it on to change its picture and sound."),
            };
            return vec![welcome(IconName::Tv, title, text, cx).into_any_element()];
        }

        let mut quick = Vec::new();
        for key in ["pictureMode", "backlight"] {
            if let Some(i) = self.controls.iter().position(|c| c.setting.key == key) {
                quick.push(self.control(i, on, cx));
            }
        }
        quick.push(level("Volume", "Volume", &self.volume, on, on, cx).into_any_element());
        quick.push(
            row(
                "Mute",
                Switch::new("mute").accessibility_label("Mute").checked(state.muted == Some(true)).disabled(!on).on_change(
                    cx.listener(|this, on: &bool, _, cx| {
                        let mute = *on;
                        if let Link::Ready(status) = &mut this.link {
                            status.state.muted = Some(mute);
                        }
                        this.send(Request::SetMute { mute }, cx);
                    }),
                ),
            )
            .into_any_element(),
        );
        let blank = row(
            v_flex()
                .child("Blank the screen")
                .child(muted("The TV stays on. Move the mouse or press a key to bring it back.", cx).text_xs()),
            Button::new("blank").small().label(if blanked { "Show screen" } else { "Blank" }).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.send(Request::Screen { on: blanked }, cx);
                    if !blanked {
                        unblank_on_input();
                    }
                },
            )),
        );
        let profiles = crate::profiles::SUPPORTED.then(|| group("Profiles", self.profile_tiles(status, cx), cx).into_any_element());
        let mut page: Vec<_> = profiles.into_iter().collect();
        page.extend([
            group("Quick controls", card(quick, cx), cx).into_any_element(),
            card(vec![blank.into_any_element()], cx).into_any_element(),
        ]);
        page
    }

    fn settings_page(&self, wanted: Group, on: bool, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut rows = |advanced| {
            let shown = |c: &Control| c.setting.group == wanted && c.setting.advanced == advanced;
            let mut rows = Vec::new();
            for i in 0..self.controls.len() {
                if shown(&self.controls[i]) {
                    rows.push(self.control(i, on, cx));
                }
            }
            rows
        };
        let (common, advanced) = (rows(false), rows(true));
        let mut page = Vec::new();
        if on && self.all_hidden(wanted) {
            page.push(Alert::warning("unreported", hidden("these settings")).title("These may not match your TV").into_any_element());
        }
        page.push(card(common, cx).into_any_element());
        page.push(self.advanced(advanced, cx));
        page
    }

    /// Whether the TV reports nothing in a group: one warning then covers the page.
    fn all_hidden(&self, group: Group) -> bool {
        self.controls.iter().filter(|c| c.setting.group == group).all(|c| !c.reported)
    }

    /// What most people never change, folded away until asked for.
    pub(super) fn advanced(&self, rows: Vec<AnyElement>, cx: &Context<Self>) -> AnyElement {
        let icon = if self.advanced { IconName::ChevronDown } else { IconName::ChevronRight };
        v_flex()
            .gap_2()
            .items_start()
            .child(
                Button::new("advanced")
                    .ghost()
                    .small()
                    .icon(Icon::new(icon))
                    .label("Advanced")
                    .text_color(cx.theme().muted_foreground)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.advanced = !this.advanced;
                        cx.notify();
                    })),
            )
            .when(self.advanced, |v| v.child(card(rows, cx)))
            .into_any_element()
    }

    fn control(&self, i: usize, on: bool, cx: &mut Context<Self>) -> AnyElement {
        let Control { setting, widget, known, reported, .. } = &self.controls[i];
        let label = setting.label;
        let warn = on && !reported && !self.all_hidden(setting.group);
        let side = h_flex().gap_2().child(label).when(warn, |d| {
            let text = hidden(label);
            d.child(
                div()
                    .id(("hidden", i))
                    .flex_none()
                    .child(Icon::new(IconName::TriangleAlert).small().text_color(cx.theme().warning))
                    .tooltip(move |window, cx| {
                        let text = text.clone();
                        Tooltip::element(move |_, _| div().max_w(px(300.)).child(text.clone())).build(window, cx)
                    }),
            )
        });
        let (state, choices) = match widget {
            Widget::Level(state) => return level(side, label, state, on, *known, cx).into_any_element(),
            Widget::Choice(state, choices) => (state, choices),
        };
        let selected = state.read(cx).selected_index(cx).map(|ix| ix.row);

        if let [(off, _), (yes, _)] = choices.as_slice()
            && (off.as_str(), yes.as_str()) == ("off", "on")
            // A switch cannot look undecided; the buttons below can.
            && *known
        {
            let switch = Switch::new(("set", i))
                .accessibility_label(label)
                .checked(selected == Some(1))
                .disabled(!on)
                .on_change(cx.listener(move |this, on: &bool, window, cx| {
                    this.choose(i, usize::from(*on), window, cx);
                }));
            return row(side, switch).into_any_element();
        }
        // Short lists show every option at once.
        let length: usize = choices.iter().map(|(_, l)| l.chars().count()).sum();
        if choices.len() <= 4 && length <= 24 {
            let labels: Vec<SharedString> = choices.iter().map(|(_, label)| label.clone().into()).collect();
            let panel = cx.entity().downgrade();
            let choice = segments(&format!("set-{i}"), &labels, selected, on, cx, move |n, window, cx| {
                let _ = panel.update(cx, |this, cx| this.choose(i, n, window, cx));
            });
            return row(side, choice).into_any_element();
        }
        let select = Select::new(state).placeholder("Choose…").disabled(!on).accessibility_label(label);
        row(side, div().w(CONTROL).child(select)).into_any_element()
    }

    /// Picks one of a setting's choices.
    fn choose(&mut self, i: usize, n: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Widget::Choice(state, choices) = &self.controls[i].widget else { return };
        let Some((value, _)) = choices.get(n).cloned() else { return };
        state.update(cx, |s, cx| s.set_selected_index(Some(IndexPath::new(n)), window, cx));
        self.set(i, value.into(), cx);
    }

    fn automation(&self, status: &Status, cx: &mut Context<Self>) -> Vec<AnyElement> {
        type Field = fn(&mut Automation) -> &mut bool;
        let a = &status.automation;
        let label = |id: &str| {
            let input = status.state.inputs.iter().find(|i| i.id == id);
            input.map_or_else(|| id.replace('_', " "), |i| i.label.clone())
        };
        let known = a.pc_input.is_some();
        let on: &[(&str, Field, bool)] = &[
            ("When the PC starts", |a| &mut a.on_at_start, true),
            ("When the PC or its display wakes", |a| &mut a.on_at_wake, true),
        ];
        let off: &[(&str, Field, bool)] = &[
            ("When the PC shuts down", |a| &mut a.off_at_shutdown, true),
            ("When the PC sleeps", |a| &mut a.off_at_sleep, true),
            ("While someone streams or uses this PC remotely", |a| &mut a.off_while_remote, true),
        ];
        let off = if cfg!(windows) { off } else { &off[..2] };
        let input: &[(&str, Field, bool)] = &[
            ("Leave the TV alone while it shows another input", |a| &mut a.only_if_pc_input, known),
        ];
        let advanced: &[(&str, Field, bool)] = &[
            ("Switch to this PC after turning on", |a| &mut a.select_pc_input, known),
            ("Turn off when the PC restarts", |a| &mut a.off_at_restart, true),
            ("Blank the TV when Windows turns the display off", |a| &mut a.blank_with_display, true),
        ];
        let advanced = if cfg!(windows) { advanced } else { &advanced[..2] };

        let mut values = a.clone();
        let mut next = 0_usize;
        let mut switches = |list: &[(&'static str, Field, bool)], cx: &mut Context<Self>| {
            let mut rows = Vec::new();
            for &(text, field, enabled) in list {
                next += 1;
                let switch = Switch::new(("auto", next))
                    .accessibility_label(text)
                    .checked(*field(&mut values) && enabled)
                    .disabled(!enabled)
                    .on_change(cx.listener(move |this, on: &bool, _, cx| {
                        let on = *on;
                        this.set_automation(|a| *field(a) = on, cx);
                    }));
                rows.push(row(text, switch).into_any_element());
            }
            rows
        };
        let on = switches(on, cx);
        let off = switches(off, cx);
        let input = switches(input, cx);
        let advanced = switches(advanced, cx);

        // Only an actual input qualifies; a streaming app has no cable to this PC.
        let current = state_input(status).filter(|c| Some(c) != a.pc_input.as_ref());
        let pc = a.pc_input.as_deref().map_or_else(|| "Not set".into(), label);
        let choose = h_flex().gap_3().child(muted(pc, cx)).when_some(current, |r, id| {
            r.child(Button::new("pc-input").small().label(format!("Use {}", label(&id))).on_click(cx.listener(
                move |this, _, _, cx| {
                    let id = id.clone();
                    this.set_automation(|a| a.pc_input = Some(id), cx);
                },
            )))
        });
        let mut pc_rows = vec![row("The input this PC is plugged into", choose).into_any_element()];
        pc_rows.extend(input);
        vec![
            group("Turn the TV on", card(on, cx), cx).into_any_element(),
            group("Turn the TV off", card(off, cx), cx).into_any_element(),
            group("This PC's input", card(pc_rows, cx), cx).into_any_element(),
            self.advanced(advanced, cx),
        ]
    }

    fn app_settings(&self, status: &Status, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut page = Vec::new();
        let mut rows = Vec::new();
        if let Some(on) = self.autostart {
            let switch = Switch::new("autostart")
                .accessibility_label("Show the tray icon when I sign in")
                .checked(on)
                .on_change(cx.listener(|this, on: &bool, _, cx| {
                    let Some(auto) = autostart() else { return };
                    match if *on { auto.enable() } else { auto.disable() } {
                        Ok(()) => this.autostart = Some(*on),
                        Err(e) => this.error = Some(e.to_string()),
                    }
                    cx.notify();
                }));
            rows.push(row("Show the tray icon when I sign in", switch).into_any_element());
        }
        rows.extend(self.version_rows(cx));
        page.push(group("App", card(rows, cx), cx).into_any_element());
        if let Some(tv) = &status.tv {
            let macs = v_flex().items_end().children(tv.macs.iter().map(|mac| muted(mac.clone(), cx)));
            let forget = Button::new("forget")
                .small()
                .label("Forget this TV")
                .on_click(cx.listener(|this, _, _, cx| this.send(Request::Forget, cx)));
            page.push(group("TV", card(vec![row(tv.name.clone(), forget).into_any_element()], cx), cx).into_any_element());
            let rows = vec![
                row("Address", muted(tv.host.clone(), cx)).into_any_element(),
                row("Hardware addresses, used to turn it on", macs).into_any_element(),
            ];
            page.push(self.advanced(rows, cx));
        }
        page
    }

    /// Shown when the installed service is not the one this window came with.
    fn service_bar(&self, cx: &mut Context<Self>) -> Div {
        let button = Button::new("update-service")
            .primary()
            .label(if self.installing { "Updating…" } else { "Update" })
            .loading(self.installing)
            .on_click(cx.listener(|this, _, _, cx| this.install(cx)));
        bar("Update the background service", "It is from another version. Windows will ask for permission.", cx).child(button)
    }

    /// Offers a new version of tvlink.
    fn update_bar(&self, cx: &mut Context<Self>) -> Option<Div> {
        use update::State;
        let updater = update::shared(cx);
        let (found, label, busy) = match &updater.read(cx).state {
            State::Available(found) => (found, "Update".to_owned(), false),
            State::Downloading(found, percent) => (found, format!("Downloading… {percent}%"), true),
            State::Installing(found) => (found, "Installing…".to_owned(), true),
            State::Idle | State::Current => return None,
        };
        let title = format!("tvlink {} is available", found.release.version);
        let button = Button::new("update").primary().label(label).loading(busy).on_click(move |_, _, cx| {
            updater.update(cx, |updater, cx| updater.install(cx));
        });
        Some(bar(title, "Windows will ask for permission. tvlink then closes and opens again.", cx).child(button))
    }

    /// The version, and where and how often to look for new ones.
    fn version_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        const EVERY: [(&str, Every); 3] =
            [("Daily", Every::Day), ("Weekly", Every::Week), ("Never", Every::Never)];
        const TRACKS: [(&str, Track); 2] = [("Stable", Track::Stable), ("Nightly", Track::Nightly)];
        let updater = update::shared(cx);
        let version = format!("Version {VERSION}");
        let this = updater.read(cx);
        if !this.supported() {
            return vec![row(version, muted("Does not update itself", cx)).into_any_element()];
        }
        let current = matches!(this.state, update::State::Current) && !this.checking;
        let (every, track) = (this.every(), this.track());
        let check = Button::new("check").small().label("Check now").loading(this.checking).on_click({
            let updater = updater.clone();
            move |_, _, cx| updater.update(cx, |u, cx| u.check(true, cx))
        });
        let check = h_flex().gap_3().children(current.then(|| muted("Up to date", cx))).child(check);
        let mut rows = vec![row(version, check).into_any_element()];

        let labels = EVERY.map(|(label, _)| label.into());
        let selected = EVERY.iter().position(|(_, e)| *e == every);
        let choice = segments("every", &labels, selected, true, cx, {
            let updater = updater.clone();
            move |n, _, cx| updater.update(cx, |u, cx| u.set_every(EVERY[n].1, cx))
        });
        rows.push(row("Check for updates", choice).into_any_element());

        if this.has_nightly() {
            let hint = match track {
                Track::Nightly => "The newest changes, with less testing",
                Track::Stable if is_nightly(VERSION) => "This nightly stays until a newer stable version is out",
                Track::Stable => "Finished versions only",
            };
            let label = v_flex().child("Update channel").child(muted(hint, cx).text_xs());
            let labels = TRACKS.map(|(label, _)| label.into());
            let selected = TRACKS.iter().position(|(_, t)| *t == track);
            let choice = segments("track", &labels, selected, true, cx, move |n, _, cx| {
                updater.update(cx, |u, cx| u.set_track(TRACKS[n].1, cx));
            });
            rows.push(row(label, choice).into_any_element());
        }
        rows
    }

    fn undo_bar(&self, seconds: u64, cx: &mut Context<Self>) -> Div {
        let undo = cx.listener(|this, _: &ClickEvent, _, cx| this.undo(cx));
        let keep = cx.listener(|this, _: &ClickEvent, _, cx| this.send(Request::Keep, cx));
        confirm_bar("Keep this change?", seconds, undo, keep, cx)
    }
}

impl Render for Panel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut sidebar = None;
        let mut undo_bar = None;
        let mut title = None;
        let mut service_bar = None;
        let body: Vec<AnyElement> = match &self.link {
            Link::Connecting => vec![muted("Connecting…", cx).into_any_element()],
            Link::NotRunning => vec![self.not_running(cx).into_any_element()],
            Link::Failed(e) => vec![Alert::error("link", e.clone()).into_any_element()],
            Link::Ready(status) if status.tv.is_none() => vec![self.setup(false, cx).into_any_element()],
            Link::Ready(status) => {
                sidebar = Some(self.sidebar(status, cx));
                let other = status.version != VERSION;
                service_bar = (cfg!(windows) && other).then(|| self.service_bar(cx));
                undo_bar = self.trial_bar(cx).or_else(|| {
                    // While a profile is being tried or undone, that decides for the TV as well.
                    let busy = crate::profiles::shared(cx).read(cx).busy;
                    status.undo_in.filter(|_| !busy).map(|s| self.undo_bar(s, cx))
                });
                title = PAGES.iter().find(|(page, ..)| *page == self.page).map(|(_, title, _)| *title);
                if let (Page::Profiles, Some(editor)) = (self.page, &self.editor) {
                    title = Some(editor.title());
                }
                let on = status.state.power == PowerState::On;
                match self.page {
                    _ if status.needs_pairing => vec![self.setup(true, cx).into_any_element()],
                    Page::Home => self.home(status, cx),
                    Page::Picture => self.settings_page(Group::Picture, on, cx),
                    Page::Game => self.settings_page(Group::Game, on, cx),
                    Page::Profiles => self.profiles_page(cx),
                    Page::Automation => self.automation(status, cx),
                    Page::Settings => self.app_settings(status, cx),
                }
            }
        };
        let note = match (&self.link, self.page) {
            (Link::Ready(s), Page::Picture | Page::Game) if s.state.power != PowerState::On => {
                Some("Turn the TV on to change these.")
            }
            (_, Page::Game) => Some("Some of these only work while the picture mode is Game Optimizer."),
            (_, Page::Profiles) if self.editor.is_some() => Some("Whatever you leave at “Don’t change” stays as it is when you use the profile."),
            (_, Page::Profiles) => Some("Switch your display and TV settings together, by hand or when a program starts."),
            _ => None,
        };
        let update_bar = self.update_bar(cx);
        // Setup replaces the service as well.
        let service_bar = service_bar.filter(|_| update_bar.is_none());
        let update_error = update::shared(cx).read(cx).error.clone().map(|error| {
            Alert::error("update-error", error).on_close(|_, _, cx| {
                update::shared(cx).update(cx, |updater, cx| {
                    updater.error = None;
                    cx.notify();
                });
            })
        });
        let profile_error = crate::profiles::shared(cx).read(cx).error.clone().map(|error| {
            Alert::error("profile-error", error).on_close(|_, _, cx| {
                crate::profiles::shared(cx).update(cx, |runner, cx| {
                    runner.error = None;
                    cx.notify();
                });
            })
        });
        let error = self.error.clone().map(|error| {
            Alert::error("error", error).on_close(cx.listener(|this, _, _, cx| {
                this.error = None;
                cx.notify();
            }))
        });
        let heading = title.map(|title| {
            v_flex()
                .gap_1()
                .child(div().text_xl().font_weight(FontWeight::SEMIBOLD).child(title))
                .children(note.map(|note| muted(note, cx)))
        });
        let page = v_flex().w_full().max_w(px(760.)).mx_auto().gap_5().p_6().children(error).children(profile_error).children(update_error).children(update_bar).children(service_bar).children(heading).children(body);
        let has_sidebar = sidebar.is_some();
        let editor_buttons = self.editor_buttons(cx).filter(|_| has_sidebar);
        v_flex()
            .size_full()
            .bg(cx.theme().sidebar)
            .text_color(cx.theme().foreground)
            .text_sm()
            .child(TitleBar::new().child(muted("tvlink", cx).text_xs()))
            .child(
                div().flex().flex_1().min_h_0().children(sidebar).child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .bg(cx.theme().background)
                        .when(has_sidebar, |v| v.rounded_tl(px(12.)))
                        .child(
                            // A new id per page, so that each starts at its top.
                            div()
                                .id(("scroll", self.page as usize * 2 + usize::from(self.editor.is_some())))
                                .flex_1()
                                .min_h_0()
                                .overflow_y_scroll()
                                .child(page),
                        )
                        .children(editor_buttons)
                        .children(undo_bar),
                ),
            )
    }
}

/// A row of buttons of which one is chosen, for lists short enough to show whole.
pub(super) fn segments(
    id: &str,
    labels: &[SharedString],
    selected: Option<usize>,
    on: bool,
    cx: &App,
    choose: impl Fn(usize, &mut Window, &mut App) + Clone + 'static,
) -> Div {
    let mut segments = h_flex().w(CONTROL).p(px(3.)).gap(px(2.)).rounded(cx.theme().radius).bg(cx.theme().muted);
    for (n, label) in labels.iter().enumerate() {
        let (current, choose) = (selected == Some(n), choose.clone());
        segments = segments.child(
            Button::new(SharedString::from(format!("{id}-{n}")))
                .ghost()
                .small()
                .flex_1()
                .px_1()
                .label(label.clone())
                .disabled(!on)
                .text_color(if current && on { cx.theme().foreground } else { cx.theme().muted_foreground })
                .when(current, |b| b.bg(cx.theme().secondary))
                .on_click(move |_, window, cx| choose(n, window, cx)),
        );
    }
    segments
}

/// Asks to confirm something that undoes itself.
pub(super) fn confirm_bar(
    title: &'static str,
    seconds: u64,
    undo: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    keep: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> Div {
    let text = match seconds {
        0 => "Going back…".to_owned(),
        s => format!("Going back in {s} s, in case you cannot see the screen."),
    };
    h_flex()
        .flex_none()
        .mx_6()
        .mb_4()
        .px_4()
        .py_3()
        .gap_3()
        .rounded(cx.theme().radius_lg)
        .border_1()
        .border_color(cx.theme().primary)
        .bg(cx.theme().group_box)
        .child(
            v_flex()
                .flex_1()
                .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                .child(muted(text, cx)),
        )
        .child(Button::new("undo").label("Undo").on_click(undo))
        .child(Button::new("keep").primary().label("Keep").on_click(keep))
}

/// A message above the page. The caller adds a button.
fn bar(title: impl Into<SharedString>, text: &'static str, cx: &App) -> Div {
    h_flex()
        .px_4()
        .py_3()
        .gap_3()
        .rounded(cx.theme().radius_lg)
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().group_box)
        .child(
            v_flex()
                .flex_1()
                .child(div().font_weight(FontWeight::SEMIBOLD).child(title.into()))
                .child(muted(text, cx)),
        )
}

/// Turning off takes this PC's screen with it, so a stray click must not do it.
fn confirm_off(window: &mut Window, cx: &mut Context<Panel>) {
    let panel = cx.entity().downgrade();
    window.open_alert_dialog(cx, move |dialog, _, _| {
        let panel = panel.clone();
        dialog
            .title("Turn off the TV?")
            .description("If it is your only screen, you will need the remote to turn it back on.")
            .show_cancel(true)
            .cancel_text("Cancel")
            .ok_text("Turn off")
            .ok_variant(ButtonVariant::Danger)
            .on_ok(move |_, _, cx| {
                let _ = panel.update(cx, |this, cx| this.send(Request::PowerOff, cx));
                true
            })
    });
}

fn state_input(status: &Status) -> Option<String> {
    let current = status.state.input.as_ref()?;
    status.state.inputs.iter().any(|i| &i.id == current).then(|| current.clone())
}

/// A centered message with something to do about it.
fn welcome(icon: IconName, title: impl Into<SharedString>, text: &'static str, cx: &App) -> Div {
    v_flex()
        .w_full()
        .pt(px(72.))
        .gap_4()
        .items_center()
        .child(
            div()
                .p_4()
                .rounded_full()
                .bg(cx.theme().primary.opacity(0.14))
                .child(Icon::new(icon).size_8().text_color(cx.theme().primary)),
        )
        .child(
            v_flex()
                .gap_1()
                .items_center()
                .max_w(px(420.))
                .text_center()
                .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child(title.into()))
                .child(muted(text, cx)),
        )
}

pub(super) fn group(title: &'static str, content: impl IntoElement, cx: &App) -> Div {
    v_flex()
        .gap_2()
        .child(muted(title, cx).font_weight(FontWeight::MEDIUM))
        .child(content)
}

/// Rows on one surface, with a line between them.
pub(super) fn card(rows: Vec<AnyElement>, cx: &App) -> Div {
    let line = cx.theme().border;
    v_flex()
        .w_full()
        .rounded(cx.theme().radius_lg)
        .border_1()
        .border_color(line)
        .bg(cx.theme().group_box)
        .children(rows.into_iter().enumerate().map(|(i, row)| {
            div().px_4().when(i > 0, |d| d.border_t_1().border_color(line)).child(row)
        }))
}

pub(super) fn row(label: impl IntoElement, control: impl IntoElement) -> Div {
    h_flex()
        .min_h(px(50.))
        .py_2()
        .gap_4()
        .child(div().flex_1().min_w_0().child(label))
        .child(div().flex_none().child(control))
}

pub(super) fn muted(text: impl Into<SharedString>, cx: &App) -> Div {
    div().text_color(cx.theme().muted_foreground).child(text.into())
}

/// Why a value may be wrong. LG withholds some settings from the network.
fn hidden(what: &str) -> SharedString {
    format!(
        "Your TV does not report {what}. You see the last value set in tvlink, or a blank if there is none. \
         Changes made with the remote do not appear here."
    )
    .into()
}

fn level(
    side: impl IntoElement,
    label: &'static str,
    state: &Entity<SliderState>,
    on: bool,
    known: bool,
    cx: &App,
) -> Div {
    let value = state.read(cx).value().end().round();
    let text = if on && known { format!("{value}") } else { "–".into() };
    row(
        side,
        h_flex()
            .w(CONTROL)
            .gap_3()
            .when(!on, |d| d.opacity(0.4))
            .child(div().flex_1().child(Slider::new(state).disabled(!on).accessibility_label(label)))
            .child(muted(text, cx).w(px(28.)).flex_none().text_right()),
    )
}

