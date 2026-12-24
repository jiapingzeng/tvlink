//! The page for saved setups and the programs that use them.

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme, Disableable, Icon, Sizable, WindowExt,
        button::{Button, ButtonVariant, ButtonVariants},
        h_flex,
        menu::{DropdownMenu, PopupMenuItem},
        v_flex,
    },
    prelude::FluentBuilder,
};
use tvlink_core::profiles::{Rule, tv_now};

use super::{*, view::{card, confirm_bar, group, muted, row}};
use crate::{display, profiles::{Runner, shared}, update::away};

impl Panel {
    pub(super) fn profiles_page(&self, cx: &Context<Self>) -> Vec<AnyElement> {
        let runner = shared(cx);
        let runner = runner.read(cx);
        let mut page = Vec::new();
        if let Some(editor) = &self.editor {
            return self.editor_page(editor, runner, cx);
        }
        page.push(group("Your profiles", card(self.profile_rows(runner, cx), cx), cx).into_any_element());
        let presets = self.preset_rows(runner, cx);
        if !presets.is_empty() {
            page.push(group("Ready-made", card(presets, cx), cx).into_any_element());
        }
        if !runner.profiles().is_empty() {
            page.push(group("Switch while a program runs", card(self.program_rows(runner, cx), cx), cx).into_any_element());
        }
        page
    }

    /// The profiles as large buttons, for the first page.
    pub(super) fn profile_tiles(&self, status: &Status, cx: &Context<Self>) -> Div {
        let runner = shared(cx);
        let runner = runner.read(cx);
        let tv = tv_now(status);
        let idle = !runner.busy && runner.undo_in().is_none();
        let tile = |id: ElementId, icon: IconName, name: SharedString, text: String, current: bool| {
            let tint = if current { cx.theme().primary } else { cx.theme().muted_foreground };
            Button::new(id)
                .ghost()
                .w(px(314.))
                .h(px(64.))
                .px_4()
                .justify_start()
                .rounded(cx.theme().radius_lg)
                .border_1()
                .border_color(if current { cx.theme().primary } else { cx.theme().border })
                .bg(if current { cx.theme().primary.opacity(0.12) } else { cx.theme().group_box })
                .child(
                    h_flex().w(px(280.)).gap_3().child(Icon::new(icon).size_5().flex_none().text_color(tint)).child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .items_start()
                            .child(div().max_w_full().truncate().text_color(cx.theme().foreground).child(name))
                            .child(muted(text, cx).max_w_full().truncate().text_xs()),
                    ),
                )
        };
        let mut tiles = h_flex().gap_3().flex_wrap();
        for profile in runner.profiles() {
            let id = profile.id;
            let current = runner.is_current(profile, &tv);
            let name = profile.name.clone().into();
            let switching = runner.switching == Some(id);
            let text = if switching { "Switching…".to_owned() } else { profile.setup.summary() };
            let button = tile(("tile", id as usize).into(), IconName::Layers, name, text, current);
            tiles = tiles.child(
                button.disabled(!idle).on_click(move |_, _, cx| shared(cx).update(cx, |r, cx| r.choose(id, cx))),
            );
        }
        if runner.profiles().is_empty() {
            let text = "Switch display and TV settings together".to_owned();
            let button = tile("first-profile".into(), IconName::Plus, "Add a profile".into(), text, false);
            tiles = tiles.child(button.on_click(cx.listener(|this, _, _, cx| {
                this.page = Page::Profiles;
                shared(cx).update(cx, |r, cx| r.look_at_display(true, cx));
                cx.notify();
            })));
        }
        tiles
    }

    fn profile_rows(&self, runner: &Runner, cx: &Context<Self>) -> Vec<AnyElement> {
        let idle = !runner.busy && runner.undo_in().is_none();
        let mut rows = Vec::new();
        for profile in runner.profiles() {
            let id = profile.id;
            let used = runner.in_use().filter(|(used, _)| *used == id);
            let switching = (runner.switching == Some(id)).then(|| "Switching…".to_owned());
            let note = switching.or(used.map(|(_, program)| format!("In use until {program} closes")));
            let text = v_flex()
                .child(div().truncate().child(profile.name.clone()))
                .child(muted(profile.setup.summary(), cx).text_xs())
                .children(note.map(|n| div().text_xs().text_color(cx.theme().success).child(n)));
            let (name, panel) = (SharedString::from(profile.name.clone()), cx.entity().downgrade());
            let more = Button::new(("more", id as usize))
                .ghost()
                .small()
                .icon(Icon::new(IconName::Ellipsis))
                .accessibility_label("More")
                .disabled(!idle || used.is_some())
                .dropdown_menu(move |menu, _, _| {
                    let (delete, panel) = (name.clone(), panel.clone());
                    menu.item(PopupMenuItem::new("Edit").on_click(move |_, window, cx| {
                        let _ = panel.update(cx, |this, cx| this.edit(Some(id), window, cx));
                    }))
                    .item(PopupMenuItem::new("Delete").on_click(move |_, window, cx| {
                        let title = format!("Delete “{delete}”?");
                        let text = "Programs that use it will no longer switch anything.";
                        confirm(title, text, "Delete", window, cx, move |cx| {
                            shared(cx).update(cx, |r, cx| r.delete(id, cx));
                        });
                    }))
                });
            let choose = Button::new(("use", id as usize))
                .small()
                .label("Use")
                .disabled(!idle)
                .on_click(move |_, _, cx| shared(cx).update(cx, |r, cx| r.choose(id, cx)));
            rows.push(row(text, h_flex().gap_1().child(choose).child(more)).into_any_element());
        }
        let text = v_flex()
            .child("Make a profile")
            .child(muted("Choose the resolution, refresh rate, HDR and TV settings.", cx).text_xs());
        let new = Button::new("new-profile")
            .small()
            .label("New…")
            .on_click(cx.listener(|this, _, window, cx| this.edit(None, window, cx)));
        rows.push(row(text, new).into_any_element());
        rows
    }

    fn preset_rows(&self, runner: &Runner, cx: &Context<Self>) -> Vec<AnyElement> {
        let idle = !runner.busy && runner.undo_in().is_none();
        let mut rows = Vec::new();
        for (i, (name, setup)) in runner.presets().into_iter().enumerate() {
            let text = v_flex().child(name.clone()).child(muted(setup.summary(), cx).text_xs());
            let add = Button::new(("preset", i)).small().label("Add").disabled(!idle).on_click(move |_, _, cx| {
                shared(cx).update(cx, |r, cx| r.put(None, &name, setup.clone(), cx));
            });
            rows.push(row(text, add).into_any_element());
        }
        rows
    }

    fn program_rows(&self, runner: &Runner, cx: &Context<Self>) -> Vec<AnyElement> {
        let choices: Vec<(u32, SharedString)> = runner.profiles().iter().map(|p| (p.id, p.name.clone().into())).collect();
        let mut rows = Vec::new();
        for (i, rule) in runner.rules().iter().enumerate() {
            let profile = runner.get(rule.profile);
            let untried = profile.is_some_and(|p| !p.confirmed);
            let text = v_flex()
                .child(div().truncate().child(rule.title.clone()))
                .child(muted(rule.program.clone(), cx).text_xs())
                .when(untried, |v| {
                    v.child(div().text_xs().text_color(cx.theme().warning).child("Use this profile once and keep it first"))
                });
            let (rule, choices) = (rule.clone(), choices.clone());
            let current = rule.profile;
            let button = Button::new(("rule", i))
                .small()
                .label(profile.map(|p| p.name.clone()).unwrap_or_default())
                .icon(Icon::new(IconName::ChevronDown))
                .dropdown_menu(move |mut menu, _, _| {
                    for (id, name) in choices.clone() {
                        let rule = Rule { profile: id, ..rule.clone() };
                        menu = menu.item(PopupMenuItem::new(name).checked(id == current).on_click(move |_, _, cx| {
                            shared(cx).update(cx, |r, cx| r.set_rule(rule.clone(), cx));
                        }));
                    }
                    let (steam, remove) = (rule.program.clone(), rule.program.clone());
                    menu.separator()
                        .item(PopupMenuItem::new("Copy Steam launch option").on_click(move |_, _, cx| {
                            if let Some(text) = launch_option(&steam) {
                                cx.write_to_clipboard(ClipboardItem::new_string(text));
                            }
                        }))
                        .item(PopupMenuItem::new("Remove").on_click(move |_, _, cx| {
                            shared(cx).update(cx, |r, cx| r.remove_rule(&remove, cx));
                        }))
                });
            rows.push(row(text, button).into_any_element());
        }

        let text = v_flex()
            .child("Add a program")
            .child(muted("Your current setup comes back when it closes.", cx).text_xs());
        let running = if self.programs.is_some() { "Hide running" } else { "Show running" };
        let buttons = h_flex()
            .gap_2()
            .child(Button::new("running").small().ghost().label(running).on_click(cx.listener(|this, _, _, cx| {
                if this.programs.take().is_none() {
                    this.list_programs(cx);
                }
                cx.notify();
            })))
            .child(Button::new("browse").small().label("Browse…").loading(self.browsing).on_click(cx.listener(
                |this, _, _, cx| this.browse(cx),
            )));
        rows.push(row(text, buttons).into_any_element());
        if let Some(program) = &self.picked {
            rows.push(self.new_rule("picked", program, &choices, cx));
        }
        let Some(programs) = &self.programs else { return rows };
        let new = programs.iter().filter(|p| !runner.rules().iter().any(|r| r.program.eq_ignore_ascii_case(&p.file)));
        let mut any = false;
        for (i, program) in new.enumerate() {
            any = true;
            rows.push(self.new_rule(("program", i), program, &choices, cx));
        }
        if !any {
            rows.push(row(muted("No other program has a window open.", cx), div()).into_any_element());
        }
        rows
    }

    /// A program that has no profile yet, and the profiles to give it.
    fn new_rule(
        &self,
        id: impl Into<ElementId>,
        program: &display::Program,
        choices: &[(u32, SharedString)],
        cx: &Context<Self>,
    ) -> AnyElement {
        let text = v_flex()
            .child(div().truncate().child(program.title.clone()))
            .child(muted(program.file.clone(), cx).text_xs());
        let (program, choices, panel) = (program.clone(), choices.to_vec(), cx.entity().downgrade());
        let button = Button::new(id)
            .small()
            .label("Choose profile")
            .icon(Icon::new(IconName::ChevronDown))
            .dropdown_menu(move |mut menu, _, _| {
                for (id, name) in choices.clone() {
                    let rule = Rule { program: program.file.clone(), title: program.title.clone(), profile: id };
                    let panel = panel.clone();
                    menu = menu.item(PopupMenuItem::new(name).on_click(move |_, _, cx| {
                        shared(cx).update(cx, |r, cx| r.set_rule(rule.clone(), cx));
                        let _ = panel.update(cx, |this, _| (this.programs, this.picked) = (None, None));
                    }));
                }
                menu
            });
        row(text, button).into_any_element()
    }

    fn browse(&mut self, cx: &mut Context<Self>) {
        self.browsing = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let picked = away(display::browse).await;
            let _ = this.update(cx, |this, cx| {
                this.browsing = false;
                match picked {
                    Ok(Some(program)) => this.picked = Some(program),
                    Ok(None) => {}
                    Err(e) => this.error = Some(format!("Could not choose a program: {e:#}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn list_programs(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let found = away(|| Ok(display::programs())).await.unwrap_or_default();
            let _ = this.update(cx, |this, cx| {
                this.programs = Some(found);
                cx.notify();
            });
        })
        .detach();
    }

    /// Asks whether the screen can be seen with the profile being tried.
    pub(super) fn trial_bar(&self, cx: &mut Context<Self>) -> Option<Div> {
        let runner = shared(cx);
        let seconds = runner.read(cx).undo_in()?;
        Some(confirm_bar(
            "Keep this profile?",
            seconds,
            |_, _, cx| shared(cx).update(cx, |r, cx| r.undo(cx)),
            |_, _, cx| shared(cx).update(cx, |r, cx| r.keep(cx)),
            cx,
        ))
    }
}

/// What to paste into Steam, for a game that looks at the display only as it starts.
fn launch_option(program: &str) -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    Some(format!("\"{}\" --play \"{program}\" -- %command%", exe.to_str()?))
}

fn confirm(
    title: String,
    text: &'static str,
    yes: &'static str,
    window: &mut Window,
    cx: &mut App,
    act: impl Fn(&mut App) + Clone + 'static,
) {
    window.open_alert_dialog(cx, move |dialog, _, _| {
        let act = act.clone();
        dialog
            .title(title.clone())
            .description(text)
            .show_cancel(true)
            .cancel_text("Cancel")
            .ok_text(yes)
            .ok_variant(ButtonVariant::Danger)
            .on_ok(move |_, _, cx| {
                act(cx);
                true
            })
    });
}
