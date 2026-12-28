use gpui::{App, Global, Hsla, Window, WindowAppearance, hsla, rgb, rgba};

use crate::store::{Appearance, Store};

pub const UI: &str = "Inter";
pub const DISPLAY: &str = "Inter Display";
pub const MONO: &str = "JetBrains Mono NL";

#[derive(Clone, Copy)]
pub struct Theme {
    pub dark: bool,
    pub titlebar: Hsla,
    pub page: Hsla,
    pub card: Hsla,
    pub card_soft: Hsla,
    pub card_border: Hsla,
    pub inset: Hsla,
    pub group: Hsla,
    pub separator: Hsla,
    pub control: Hsla,
    pub control_hover: Hsla,
    pub selected: Hsla,
    pub text: Hsla,
    pub text_soft: Hsla,
    pub text_faint: Hsla,
    pub chip: Hsla,
    pub chip_text: Hsla,
    pub popover: Hsla,
    pub shadow: Hsla,
    pub accent: Hsla,
    pub accent_hover: Hsla,
    pub accent_text: Hsla,
    pub accent_soft: Hsla,
    pub green: Hsla,
    pub orange: Hsla,
    pub red: Hsla,
    pub purple: Hsla,
    pub teal: Hsla,
}

impl Global for Theme {}

fn c(hex: u32) -> Hsla {
    rgb(hex).into()
}

fn ca(hex: u32) -> Hsla {
    rgba(hex).into()
}

impl Theme {
    fn dark() -> Self {
        Self {
            dark: true,
            titlebar: c(0x1e1e1e),
            page: c(0x383637),
            card: c(0x222124),
            card_soft: c(0x313133),
            card_border: ca(0xffffff12),
            inset: c(0x171719),
            group: c(0x2a2a2c),
            separator: ca(0xffffff14),
            control: c(0x3a3a3c),
            control_hover: c(0x48484b),
            selected: c(0x59585c),
            text: c(0xf5f5f7),
            text_soft: c(0xa9a9ad),
            text_faint: c(0x7f7f84),
            chip: c(0x3a3a3d),
            chip_text: c(0xf5f5f7),
            popover: c(0x2c2c2e),
            shadow: hsla(0., 0., 0., 0.35),
            accent: c(0x147dff),
            accent_hover: c(0x3a93ff),
            accent_text: c(0x3f96ff),
            accent_soft: ca(0x147dff2e),
            green: c(0x3cc264),
            orange: c(0xff9340),
            red: c(0xf0554f),
            purple: c(0x6e74f8),
            teal: c(0x35c2cf),
        }
    }

    fn light() -> Self {
        Self {
            dark: false,
            titlebar: c(0xffffff),
            page: c(0xefedec),
            card: c(0xffffff),
            card_soft: c(0xf8f7f7),
            card_border: ca(0x0000000f),
            inset: c(0xf4f4f6),
            group: c(0xf6f6f7),
            separator: ca(0x00000014),
            control: c(0xececee),
            control_hover: c(0xe0e0e3),
            selected: c(0xffffff),
            text: c(0x1d1d1f),
            text_soft: c(0x6a6a6f),
            text_faint: c(0x98989d),
            chip: c(0x1d1d1f),
            chip_text: c(0xffffff),
            popover: c(0xffffff),
            shadow: hsla(0., 0., 0., 0.10),
            accent: c(0x147dff),
            accent_hover: c(0x0a6ae6),
            accent_text: c(0x0a6ae6),
            accent_soft: ca(0x147dff1c),
            green: c(0x34b85a),
            orange: c(0xf08228),
            red: c(0xe0443e),
            purple: c(0x5a57e6),
            teal: c(0x1ba4b2),
        }
    }
}

pub fn theme(cx: &App) -> Theme {
    *cx.global::<Theme>()
}

/// Recomputes the active theme from the saved preference and the desktop's setting.
pub fn apply(window: &mut Window, cx: &mut App) {
    let dark = match Store::get(cx).appearance {
        Appearance::Dark => true,
        Appearance::Light => false,
        Appearance::System => matches!(
            window.appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        ),
    };
    cx.set_global(if dark { Theme::dark() } else { Theme::light() });
    window.refresh();
}
