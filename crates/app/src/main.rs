//! `tvlink-app`, the tray icon and settings window.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod display;
mod elevate;
mod panel;
mod profiles;
mod single;
mod theme;
mod tray;
mod update;

use futures_util::StreamExt;
use gpui_kit::{component::TitleBar, *};
use tvlink_core::ipc::Request;

use panel::Panel;

/// Things that can happen outside the window.
#[derive(Debug)]
pub enum Outside {
    Open,
    /// Use a profile.
    Profile(u32),
    /// Use a program's profile, as the program is about to start.
    Play(String, futures_channel::oneshot::Sender<()>),
    TurnOn,
    TurnOff,
    Quit,
}

#[derive(Default)]
struct Shell {
    window: Option<AnyWindowHandle>,
    /// Kept alive here; dropping it removes the icon.
    tray: Option<tray_icon::TrayIcon>,
}
impl Global for Shell {}

fn main() {
    let has = |name: &str| std::env::args().any(|a| a == name);
    if has(elevate::FINISH) {
        if let Err(error) = elevate::finish_update() {
            eprintln!("{error:#}");
        }
        return;
    }
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() == Some("--play") {
        let code = profiles::play(args).unwrap_or_else(|e| {
            eprintln!("{e:#}");
            1
        });
        std::process::exit(code);
    }
    let (send, mut outside) = futures_channel::mpsc::unbounded();
    if !single::claim(send.clone()) {
        return;
    }
    // Started at login: icon only.
    let hidden = has("--hidden");
    let failed = has("--update-failed");
    // The entry may still point to a copy from before setup existed.
    if update::installed() && let Some(auto) = panel::autostart() && auto.is_enabled().unwrap_or(false) {
        let _ = auto.enable();
    }

    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .with_quit_mode(QuitMode::Explicit)
        .run(move |cx| {
            gpui_kit::init(cx);
            update::init(failed, cx);
            profiles::init(cx);
            let tray = tray::create(send).inspect_err(|e| eprintln!("no tray icon: {e:#}")).ok();
            let has_tray = tray.is_some();
            cx.set_global(Shell { window: None, tray });
            list_profiles(cx);
            if !has_tray {
                // Without an icon there would be no way back to a closed window.
                cx.set_quit_mode(QuitMode::LastWindowClosed);
            }
            if !hidden || !has_tray {
                open(cx);
            }
            cx.spawn(async move |cx| {
                while let Some(event) = outside.next().await {
                    let runner = cx.update(|cx| profiles::shared(cx));
                    if matches!(event, Outside::Quit) {
                        // Someone has to put the displays back first.
                        let _ = runner.update(cx, |r, cx| r.wind_up(cx)).await;
                    }
                    cx.update(|cx| match event {
                        Outside::Open => open(cx),
                        Outside::Profile(id) => {
                            let known = runner.read(cx).get(id).is_some_and(|p| p.confirmed);
                            runner.update(cx, |r, cx| r.choose(id, cx));
                            if !known {
                                open(cx); // to confirm it
                            }
                        }
                        Outside::Play(program, done) => {
                            runner.update(cx, |r, cx| r.start_program(program, false, Some(done), cx));
                        }
                        Outside::TurnOn => panel::send_detached(Request::PowerOn),
                        Outside::TurnOff => panel::send_detached(Request::PowerOff),
                        Outside::Quit => cx.quit(),
                    });
                }
            })
            .detach();
        });
}

/// Keeps the profiles in the tray menu up to date.
fn list_profiles(cx: &mut App) {
    let mut shown = Vec::new();
    let mut update = move |runner: &profiles::Runner, cx: &App| {
        let now: Vec<_> = runner.profiles().iter().map(|p| (p.id, p.name.clone())).collect();
        if now != shown
            && let Some(tray) = &cx.global::<Shell>().tray
            && let Ok(menu) = tray::menu(&now)
        {
            tray.set_menu(Some(Box::new(menu)));
            shown = now;
        }
    };
    let runner = profiles::shared(cx);
    update(runner.read(cx), cx);
    cx.observe(&runner, move |runner, cx| update(runner.read(cx), cx)).detach();
}

/// Brings the window up, creating it if it was closed.
fn open(cx: &mut App) {
    let existing = cx.global::<Shell>().window;
    if existing.is_some_and(|w| w.update(cx, |_, window, _| window.activate_window()).is_ok()) {
        cx.activate(true);
        return;
    }
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::centered(None, size(px(900.), px(660.)), cx)),
        window_min_size: Some(size(px(700.), px(460.))),
        titlebar: Some(TitlebarOptions { title: Some("tvlink".into()), ..TitleBar::title_bar_options() }),
        app_id: Some("tvlink".into()),
        ..TitleBar::window_options()
    };
    let opening = gpui_kit::open_window(options, cx, |window, cx| {
        theme::apply(window, cx);
        cx.new(|cx| Panel::new(window, cx))
    });
    cx.spawn(async move |cx| match opening.await {
        Ok((window, _)) => cx.update(|cx| {
            cx.global_mut::<Shell>().window = Some(window);
            cx.activate(true);
        }),
        Err(error) => eprintln!("cannot open the window: {error:#}"),
    })
    .detach();
}
