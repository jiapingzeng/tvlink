//! Colors: three quiet surfaces and one accent, for dark and light.

use gpui_kit::{component::Theme, *};

pub fn apply(window: &mut Window, cx: &mut App) {
    Theme::sync_system_appearance(Some(window), cx);
    Theme::update(cx, |theme| {
        let dark = theme.is_dark();
        let pick = |d: u32, l: u32| -> Hsla { rgb(if dark { d } else { l }).into() };
        let page = pick(0x181a1f, 0xf7f8fa);
        let side = pick(0x111317, 0xeceef2);
        let card = pick(0x20232a, 0xffffff);
        let track = pick(0x15171b, 0xeceef2);
        let raised = pick(0x363b46, 0xffffff);
        let line = pick(0x2b2f38, 0xe3e6ec);
        let text = pick(0xe9ebef, 0x1b1e24);
        let quiet = pick(0x949ba8, 0x626a78);
        let accent = pick(0x4c8bf5, 0x2b6be4);
        let accent_hover = pick(0x639af7, 0x215dcf);
        let white: Hsla = rgb(0xffffff).into();

        theme.radius = px(7.);
        theme.radius_lg = px(10.);
        let c = &mut theme.colors;
        c.background = page;
        c.foreground = text;
        c.sidebar = side;
        c.title_bar = side;
        c.title_bar_border = side;
        c.group_box = card;
        c.muted = track;
        c.muted_foreground = quiet;
        c.border = line;
        c.input = pick(0x3a3f4b, 0xd3d8e0);
        c.popover = card;
        c.popover_foreground = text;
        c.secondary = raised;
        c.secondary_hover = pick(0x404653, 0xf1f3f6);
        c.secondary_active = pick(0x2f343e, 0xe6e9ee);
        c.secondary_foreground = text;
        c.accent = pick(0x2e323c, 0xdce2eb);
        c.accent_foreground = text;
        for color in [&mut c.primary, &mut c.button_primary, &mut c.slider_bar, &mut c.ring] {
            *color = accent;
        }
        for color in [
            &mut c.primary_hover,
            &mut c.primary_active,
            &mut c.button_primary_hover,
            &mut c.button_primary_active,
        ] {
            *color = accent_hover;
        }
        for color in
            [&mut c.primary_foreground, &mut c.button_primary_foreground, &mut c.slider_thumb, &mut c.switch_thumb]
        {
            *color = white;
        }
        c.switch = pick(0x434955, 0xc5cbd5);
    });
}
