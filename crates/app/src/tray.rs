//! The tray icon and its menu.

use std::sync::Arc;

use anyhow::Result;
use futures_channel::mpsc::UnboundedSender;
use tray_icon::{
    Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu},
};

use crate::Outside;

const SIZE: u32 = 32;
const PROFILE: &str = "profile-";

/// The menu, with the profiles to choose from.
pub fn menu(profiles: &[(u32, String)]) -> Result<Menu> {
    let menu = Menu::new();
    for (id, text) in [("open", "Open tvlink"), ("on", "Turn TV on"), ("off", "Turn TV off")] {
        menu.append(&MenuItem::with_id(id, text, true, None))?;
    }
    if !profiles.is_empty() {
        let list = Submenu::new("Use profile", true);
        for (id, name) in profiles {
            // An ampersand would underline the next letter.
            list.append(&MenuItem::with_id(format!("{PROFILE}{id}"), name.replace('&', "&&"), true, None))?;
        }
        menu.append(&list)?;
    }
    menu.append(&PredefinedMenuItem::separator())?;
    menu.append(&MenuItem::with_id("quit", "Quit", true, None))?;
    Ok(menu)
}

pub fn create(send: UnboundedSender<Outside>) -> Result<TrayIcon> {
    let tray = TrayIconBuilder::new()
        .with_tooltip("tvlink")
        .with_icon(Icon::from_rgba(pixels(), SIZE, SIZE)?)
        .with_menu(Box::new(menu(&[])?))
        .with_menu_on_left_click(false)
        .build()?;

    let clicks = send.clone();
    TrayIconEvent::set_event_handler(Some(move |event| {
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } = event
        {
            let _ = clicks.unbounded_send(Outside::Open);
        }
    }));
    MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
        let _ = send.unbounded_send(match event.id().as_ref() {
            "open" => Outside::Open,
            "on" => Outside::TurnOn,
            "off" => Outside::TurnOff,
            "quit" => Outside::Quit,
            other => match other.strip_prefix(PROFILE).and_then(|id| id.parse().ok()) {
                Some(id) => Outside::Profile(id),
                None => return,
            },
        });
    })));
    Ok(tray)
}

/// A TV on a stand, in a blue that shows on light and dark taskbars.
fn pixels() -> Vec<u8> {
    let inside = |x: u32, y: u32, l, t, r, b| (l..r).contains(&x) && (t..b).contains(&y);
    (0..SIZE * SIZE)
        .flat_map(|i| {
            let (x, y) = (i % SIZE, i / SIZE);
            let body = inside(x, y, 2, 5, 30, 24) && !((x == 2 || x == 29) && (y == 5 || y == 23));
            let screen = inside(x, y, 4, 7, 28, 22);
            let stand = inside(x, y, 14, 24, 18, 27) || inside(x, y, 9, 27, 23, 29);
            match (screen, body || stand) {
                (true, _) => [0x9c, 0xcb, 0xff, 0xff],
                (_, true) => [0x2f, 0x7d, 0xe1, 0xff],
                _ => [0; 4],
            }
        })
        .collect()
}
