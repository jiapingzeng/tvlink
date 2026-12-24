//! The form for making or changing a profile.

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme, Disableable, Icon, Sizable,
        button::{Button, ButtonVariants},
        h_flex,
        input::Input,
        menu::{DropdownMenu, PopupMenuItem},
        slider::Slider,
    },
};
use serde_json::Value;
use tvlink_core::{
    profiles::{Rate, Screen, Setup, TvSettings, picture_mode, rates, same_signal, sizes, tv_now},
    settings::Group,
};

use super::{*, view::{CONTROL, card, group, muted, row, segments}};
use crate::profiles::{Runner, shared};

const KEEP: &str = "Don’t change";

pub struct Editor {
    /// `None` for a new profile.
    id: Option<u32>,
    name: Entity<InputState>,
    screen: Screen,
    tv: TvSettings,
    /// One for each setting that is a level.
    sliders: Vec<Option<Entity<SliderState>>>,
    _subscriptions: Vec<Subscription>,
}

impl Editor {
    pub fn title(&self) -> &'static str {
        if self.id.is_some() { "Edit profile" } else { "New profile" }
    }

    fn get(&self, setting: &Setting) -> Option<&Value> {
        self.tv.get(setting.category)?.get(setting.key)
    }

    /// `None` leaves the setting out.
    fn set(&mut self, setting: &Setting, value: Option<Value>) {
        let values = self.tv.entry(setting.category.into()).or_default();
        match value {
            Some(value) => drop(values.insert(setting.key.into(), value)),
            None => drop(values.remove(setting.key)),
        }
        self.tv.retain(|_, values| !values.is_empty());
    }

    fn setup(&self) -> Setup {
        Setup { screen: self.screen.clone(), tv: self.tv.clone(), display: None }
    }

    /// A picture mode belongs to HDR or to SDR, so it goes when that changes.
    fn set_hdr(&mut self, hdr: Option<bool>, now: Option<bool>) {
        self.screen.hdr = hdr;
        let example = if hdr.or(now) == Some(true) { "hdrGame" } else { "game" };
        if picture_mode(&self.tv).is_some_and(|mode| !same_signal(mode, example)) {
            self.set(&SETTINGS[0], None);
        }
    }
}

impl Panel {
    /// Opens the form for a profile, or for a new one.
    pub(super) fn edit(&mut self, id: Option<u32>, window: &mut Window, cx: &mut Context<Self>) {
        let old = id.and_then(|id| shared(cx).read(cx).get(id).cloned()).unwrap_or_default();
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Name, such as Games").default_value(old.name));
        let mut subscriptions = vec![cx.observe(&name, |_, _, cx| cx.notify())];
        // Levels start where the TV is, which is a better guess than the middle.
        let now = match &self.link {
            Link::Ready(status) => tv_now(status),
            _ => TvSettings::new(),
        };
        let mut sliders = Vec::new();
        for setting in SETTINGS {
            let Kind::Level { min, max } = setting.kind else {
                sliders.push(None);
                continue;
            };
            let level = |all: &TvSettings| number(all.get(setting.category)?.get(setting.key)?);
            let start = level(&old.setup.tv).or_else(|| level(&now)).unwrap_or(i64::from(min + max) / 2);
            let state = slider(min, max, cx);
            state.update(cx, |s, cx| s.set_value(start as f32, window, cx));
            subscriptions.push(cx.subscribe(&state, |this, state, _: &SliderEvent, cx| {
                let value = state.read(cx).value().end().round() as i64;
                let Some(editor) = &mut this.editor else { return };
                let found = editor.sliders.iter().position(|s| s.as_ref() == Some(&state));
                if let Some(setting) = found.map(|i| &SETTINGS[i])
                    && editor.get(setting).is_some()
                {
                    editor.set(setting, Some(value.into()));
                }
                cx.notify();
            }));
            sliders.push(Some(state));
        }
        self.editor = Some(Editor {
            id,
            name,
            screen: old.setup.screen,
            tv: old.setup.tv,
            sliders,
            _subscriptions: subscriptions,
        });
        self.advanced = false;
        shared(cx).update(cx, |r, cx| r.look_at_display(true, cx));
        cx.notify();
    }

    /// Stays in view below the form.
    pub(super) fn editor_buttons(&self, cx: &Context<Self>) -> Option<Div> {
        let editor = self.editor.as_ref().filter(|_| self.page == Page::Profiles)?;
        let runner = shared(cx);
        let runner = runner.read(cx);
        let named = !editor.name.read(cx).value().trim().is_empty();
        let ready = named && editor.setup() != Setup::default() && !runner.busy && runner.undo_in().is_none();
        let buttons = h_flex()
            .flex_none()
            .px_6()
            .py_3()
            .gap_2()
            .justify_end()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(Button::new("cancel-profile").label("Cancel").on_click(cx.listener(|this, _, _, cx| {
                this.editor = None;
                cx.notify();
            })))
            .child(Button::new("save-profile").primary().label("Save").disabled(!ready).on_click(cx.listener(
                |this, _, _, cx| {
                    let Some(editor) = this.editor.take() else { return };
                    let name = editor.name.read(cx).value().trim().to_owned();
                    shared(cx).update(cx, |r, cx| r.put(editor.id, &name, editor.setup(), cx));
                    cx.notify();
                },
            )));
        Some(buttons)
    }

    pub(super) fn editor_page(&self, editor: &Editor, runner: &Runner, cx: &Context<Self>) -> Vec<AnyElement> {
        let name = div().w(CONTROL).child(Input::new(&editor.name));
        let settings = |group: Group, advanced: bool| -> Vec<AnyElement> {
            let shown = |s: &Setting| s.advanced == advanced && (advanced || s.group == group);
            let rows = SETTINGS.iter().enumerate().filter(|(_, s)| shown(s));
            rows.map(|(i, s)| self.wanted(editor, runner, i, s, cx)).collect()
        };
        vec![
            card(vec![row("Name", name).into_any_element()], cx).into_any_element(),
            group("Windows display", card(self.screen_rows(editor, runner, cx), cx), cx).into_any_element(),
            group("TV picture", card(settings(Group::Picture, false), cx), cx).into_any_element(),
            group("Game Optimizer", card(settings(Group::Game, false), cx), cx).into_any_element(),
            self.advanced(settings(Group::Game, true), cx),
        ]
    }

    fn screen_rows(&self, editor: &Editor, runner: &Runner, cx: &Context<Self>) -> Vec<AnyElement> {
        let screen = &editor.screen;
        let size_name = |(w, h): (u32, u32)| match (w, h) {
            (3840, 2160) => format!("{w} × {h} (4K)"),
            (3840, 1600) => format!("{w} × {h} (ultrawide)"),
            _ => format!("{w} × {h}"),
        };
        let mut offered = sizes(&runner.modes);
        // One the display no longer offers still has to be shown.
        offered.extend(screen.size.filter(|s| !offered.contains(s)));
        let mut choices = vec![(KEEP.to_owned(), None)];
        choices.extend(offered.into_iter().map(|s| (size_name(s), Some(s))));
        let size = pick("size", choices, screen.size, cx, |editor, size, runner| {
            editor.screen.size = size;
            // A rate that this size does not have would only fail later.
            if let Some(Rate::Exactly(hz)) = editor.screen.rate
                && !rates(&runner.modes, size).contains(&hz)
            {
                editor.screen.rate = Some(Rate::Highest);
            }
        });

        let mut choices = vec![(KEEP.to_owned(), None), ("Highest available".to_owned(), Some(Rate::Highest))];
        let mut offered = rates(&runner.modes, screen.size);
        if let Some(Rate::Exactly(hz)) = screen.rate
            && !offered.contains(&hz)
        {
            offered.push(hz);
        }
        choices.extend(offered.into_iter().map(|hz| (format!("{hz} Hz"), Some(Rate::Exactly(hz)))));
        let rate = pick("rate", choices, screen.rate, cx, |editor, rate, _| editor.screen.rate = rate);

        const HDR: [Option<bool>; 3] = [None, Some(true), Some(false)];
        let labels = [KEEP, "On", "Off"].map(SharedString::from);
        let (panel, now) = (cx.entity().downgrade(), runner.hdr());
        let selected = HDR.iter().position(|h| *h == screen.hdr);
        let hdr = segments("hdr", &labels, selected, true, cx, move |n, _, cx| {
            let _ = panel.update(cx, |this, cx| {
                if let Some(editor) = &mut this.editor {
                    editor.set_hdr(HDR[n], now);
                }
                cx.notify();
            });
        });
        vec![
            row("Resolution", size).into_any_element(),
            row("Refresh rate", rate).into_any_element(),
            row("HDR", hdr).into_any_element(),
        ]
    }

    /// One TV setting, which may be left alone.
    fn wanted(&self, editor: &Editor, runner: &Runner, i: usize, setting: &'static Setting, cx: &Context<Self>) -> AnyElement {
        let value = editor.get(setting);
        let Some(slider) = &editor.sliders[i] else {
            // Which picture modes there are depends on HDR.
            let hdr = editor.screen.hdr.or(runner.hdr()) == Some(true);
            let current = value.and_then(Value::as_str);
            let example = (hdr && matches!(setting.kind, Kind::PictureMode)).then_some("hdrGame");
            let mut choices = vec![(KEEP.to_owned(), None)];
            choices.extend(setting.choices(current.or(example)).into_iter().map(|(v, label)| (label, Some(v))));
            let choice = pick(setting.key, choices, current.map(str::to_owned), cx, move |editor, value, _| {
                editor.set(setting, value.map(Into::into));
            });
            return row(setting.label, choice).into_any_element();
        };
        let toggle = |label: &'static str, on: bool| {
            let slider = slider.clone();
            Button::new((label, i)).on_click(cx.listener(move |this, _, _, cx| {
                let start = slider.read(cx).value().end().round() as i64;
                if let Some(editor) = &mut this.editor {
                    editor.set(setting, on.then(|| start.into()));
                }
                cx.notify();
            }))
        };
        let control = h_flex().w(CONTROL).gap_3();
        let control = match value {
            None => control.child(field(toggle("set-level", true), KEEP.into(), None, cx)),
            Some(value) => control
                .child(div().flex_1().child(Slider::new(slider).accessibility_label(setting.label)))
                .child(muted(number(value).unwrap_or_default().to_string(), cx).w(px(28.)).flex_none().text_right())
                .child(toggle("leave-level", false).ghost().small().icon(Icon::new(IconName::X)).accessibility_label(KEEP)),
        };
        row(setting.label, control).into_any_element()
    }
}

/// Makes a button look like the lists on the other pages.
fn field(button: Button, text: String, icon: Option<IconName>, cx: &App) -> Button {
    let quiet = cx.theme().muted_foreground;
    let color = if text == KEEP { quiet } else { cx.theme().foreground };
    button.w(CONTROL).h(px(32.)).px_3().justify_start().child(
        h_flex()
            .w(CONTROL - px(26.))
            .justify_between()
            .child(div().truncate().text_color(color).child(text))
            .children(icon.map(|i| Icon::new(i).small().text_color(quiet))),
    )
}

/// A button with a list to choose one thing from.
fn pick<T: Clone + PartialEq + 'static>(
    id: &'static str,
    choices: Vec<(String, T)>,
    current: T,
    cx: &Context<Panel>,
    set: impl Fn(&mut Editor, T, &Runner) + Clone + 'static,
) -> Div {
    let panel = cx.entity().downgrade();
    let label = choices.iter().find(|(_, value)| *value == current).map(|(label, _)| label.clone());
    let button = field(Button::new(id), label.unwrap_or_else(|| KEEP.into()), Some(IconName::ChevronDown), cx)
        .dropdown_menu(move |menu, _, _| {
            let mut menu = menu.scrollable(true).max_h(px(320.));
            for (label, value) in choices.clone() {
                let (set, panel, checked) = (set.clone(), panel.clone(), value == current);
                menu = menu.item(PopupMenuItem::new(label).checked(checked).on_click(move |_, _, cx| {
                    let runner = shared(cx);
                    let _ = panel.update(cx, |this, cx| {
                        if let Some(editor) = &mut this.editor {
                            set(editor, value.clone(), runner.read(cx));
                        }
                        cx.notify();
                    });
                }));
            }
            menu
        });
    div().w(CONTROL).child(button)
}
