//! The palette, in a Linear-like language:
//! a near-black ladder that barely moves (a near-white one on light),
//! hairlines doing the structure, a text ladder of four steps, and the
//! solana-ui's violet spent almost nowhere: the one primary action of a
//! view, the focus outline, links, the live state. Up and down are the
//! semantic success and danger, fixed per theme. The same colors are handed
//! to gpui-component so its inputs and popovers match.

use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::{hsla, rgb, rgba, App, Global, Hsla, Window, WindowAppearance};

use crate::assets;
use crate::zoom::px;

#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub dark: bool,
    /// The window and the sidebar: the canvas.
    pub shell: Hsla,
    /// An opaque control fill a step above the cards (`#232326` on dark),
    /// for a plate drawn on top of a surface, a chart label, a menu row.
    pub raised: Hsla,
    /// Popovers, menus, dialogs and tooltips: opaque (no backdrop blur).
    pub overlay: Hsla,
    /// Titles, values, the words that matter.
    pub text: Hsla,
    /// Running text a step down from [`Palette::text`] (`#d0d6e0`).
    pub body: Hsla,
    /// Labels, inactive tabs, secondary words.
    pub muted: Hsla,
    /// Meta: placeholders, units, timestamps, disabled words.
    pub faint: Hsla,
    /// The accent, solana-ui's violet. Spend it almost nowhere.
    pub accent: Hsla,
    /// The letters on an accent fill.
    pub accent_ink: Hsla,
    /// The accent as a faint tint, for an active chip or an edited field.
    pub accent_wash: Hsla,
    pub danger: Hsla,
    pub warning: Hsla,
    pub success: Hsla,
    /// THE hairline (white at 5% on dark).
    pub border: Hsla,
    /// The hairline with emphasis (8%), and the edge of floating layers.
    pub border_strong: Hsla,
    /// A row or a button under the pointer: one step up the ladder.
    pub hover: Hsla,
    /// The selected row, the active segment.
    pub selected: Hsla,
    /// The primary button: the accent.
    pub solid: Hsla,
    pub on_solid: Hsla,
    pub selection: Hsla,
    /// The surface ladder, opaque: one, two and three steps above the
    /// canvas. Cards and panels sit on `l1`, their hover on `l2`.
    pub l1: Hsla,
    pub l2: Hsla,
    pub l3: Hsla,
    /// An opaque control (a button, an input) on the canvas.
    #[allow(dead_code)]
    pub control: Hsla,
}

impl Global for Palette {}

fn c(hex: u32) -> Hsla {
    rgb(hex).into()
}

fn ca(hex: u32) -> Hsla {
    rgba(hex).into()
}

impl Palette {
    pub fn dark() -> Palette {
        // solana-ui's violet, from the logo's gradient (#9945FF), lifted to
        // read on the near-black canvas.
        let accent = c(0xa77bff);
        Palette {
            dark: true,
            shell: c(0x08090a),
            raised: c(0x232326),
            overlay: c(0x161718),
            text: c(0xf7f8f8),
            body: c(0xd0d6e0),
            muted: c(0x8a8f98),
            faint: c(0x62666d),
            accent,
            accent_ink: c(0x140a26),
            accent_wash: accent.opacity(0.12),
            danger: c(0xf87171),
            warning: c(0xfacc15),
            success: c(0x34d399),
            border: ca(0xffffff0f),
            border_strong: ca(0xffffff1a),
            hover: ca(0xffffff0c),
            selected: ca(0xffffff15),
            solid: accent,
            on_solid: c(0x140a26),
            selection: accent.opacity(0.28),
            l1: c(0x0f1011),
            l2: c(0x141516),
            l3: c(0x191a1b),
            control: c(0x1c1c1f),
        }
    }

    pub fn light() -> Palette {
        let accent = c(0x7c3aed);
        Palette {
            dark: false,
            shell: c(0xfbfbfc),
            raised: c(0xe8e8eb),
            overlay: c(0xffffff),
            text: c(0x16171a),
            body: c(0x3a3e45),
            muted: c(0x6b6f78),
            faint: c(0x949aa3),
            accent,
            accent_ink: c(0xffffff),
            accent_wash: accent.opacity(0.10),
            danger: c(0xdc2626),
            warning: c(0xa16207),
            success: c(0x15803d),
            border: ca(0x00000014),
            border_strong: ca(0x00000021),
            hover: ca(0x0000000a),
            selected: ca(0x00000012),
            solid: accent,
            on_solid: c(0xffffff),
            selection: accent.opacity(0.22),
            l1: c(0xf5f5f6),
            l2: c(0xefeff1),
            l3: c(0xe9e9ec),
            control: c(0xffffff),
        }
    }

    /// A neutral tint for planes: near-white on dark, near-black on light.
    /// Keep it within the ladder: 0.03 to 0.10.
    pub fn wash(&self, a: f32) -> Hsla {
        if self.dark {
            hsla(0., 0., 0.92, a)
        } else {
            hsla(0., 0., 0.10, a)
        }
    }

    /// A 1px line at `a` (white on dark, black a little stronger on light).
    /// [`Palette::border`] (0.06) and [`Palette::border_strong`] (0.10) are
    /// the two to reach for first.
    pub fn hairline(&self, a: f32) -> Hsla {
        if self.dark {
            hsla(0., 0., 1., a)
        } else {
            hsla(0., 0., 0., (a * 1.35).min(0.5))
        }
    }

    /// The focus outline: the accent, 1px.
    pub fn focus(&self) -> Hsla {
        self.accent
    }

    /// The accent under the pointer: a touch lighter on dark, darker on light.
    pub fn accent_hover(&self) -> Hsla {
        shade(self.accent, if self.dark { 0.05 } else { -0.04 })
    }

    pub fn up(&self) -> Hsla {
        self.success
    }

    pub fn down(&self) -> Hsla {
        self.danger
    }

    /// Green, red, or muted for a change in percent.
    pub fn tone(&self, pct: f64) -> Hsla {
        if pct.abs() < 0.005 {
            self.muted
        } else if pct > 0. {
            self.up()
        } else {
            self.down()
        }
    }
}

/// `c` with its lightness moved by `by`.
pub fn shade(c: Hsla, by: f32) -> Hsla {
    Hsla { l: (c.l + by).clamp(0., 1.), ..c }
}

pub trait Pal {
    fn pal(&self) -> Palette;
}

impl Pal for App {
    fn pal(&self) -> Palette {
        *self.global::<Palette>()
    }
}

/// The theme the trader picked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Appearance {
    #[default]
    System,
    Light,
    Dark,
}

impl Appearance {
    pub fn is_dark(self, window: &Window) -> bool {
        match self {
            Appearance::Dark => true,
            Appearance::Light => false,
            Appearance::System => matches!(
                window.appearance(),
                WindowAppearance::Dark | WindowAppearance::VibrantDark
            ),
        }
    }
}

/// Put the palette in, and the same colors into gpui-component's theme;
/// its sizes at the zoom ([`crate::zoom`]): the font size is the rem.
pub fn apply(dark: bool, cx: &mut App) {
    if cx.try_global::<Palette>().is_some_and(|p| p.dark == dark) && Theme::global(cx).font_size == px(14.) {
        return;
    }
    let p = if dark { Palette::dark() } else { Palette::light() };
    cx.set_global(p);
    Theme::change(if dark { ThemeMode::Dark } else { ThemeMode::Light }, None, cx);
    Theme::update(cx, |t| {
        t.font_family = assets::SANS.into();
        t.mono_font_family = assets::MONO.into();
        t.font_size = px(14.);
        t.mono_font_size = px(12.);
        // 6 for controls (inputs, buttons), 10 for dialogs and toasts.
        t.radius = px(6.);
        t.radius_lg = px(10.);
        t.shadow = false;
        // Focus is a crisp accent outline on the control's own border, never
        // a soft ring around it (and nothing for a clipping parent to cut).
        t.focus_ring = false;
        let accent_hover = p.accent_hover();
        let k = &mut t.colors;
        k.background = p.shell;
        k.foreground = p.text;
        k.border = p.border;
        // An input's hairline; its fill is this at 30% on dark (a ~4% wash).
        k.input = if dark { ca(0xffffff1f) } else { ca(0x0000001c) };
        k.ring = p.accent;
        k.caret = p.accent;
        k.selection = p.selection;
        k.link = p.accent;
        k.link_hover = accent_hover;
        k.link_active = accent_hover;
        k.primary = p.solid;
        k.primary_foreground = p.on_solid;
        k.primary_hover = accent_hover;
        k.primary_active = accent_hover;
        k.button_primary = p.solid;
        k.button_primary_foreground = p.on_solid;
        k.button_primary_hover = accent_hover;
        k.button_primary_active = accent_hover;
        k.secondary = p.wash(0.06);
        k.secondary_foreground = p.text;
        k.secondary_hover = p.wash(0.09);
        k.secondary_active = p.selected;
        k.button_secondary = p.wash(0.06);
        k.button_secondary_foreground = p.text;
        k.button_secondary_hover = p.wash(0.09);
        k.button_secondary_active = p.selected;
        k.muted = p.wash(0.05);
        k.muted_foreground = p.muted;
        k.accent = p.hover;
        k.accent_foreground = p.text;
        k.popover = p.overlay;
        k.popover_foreground = p.text;
        k.list = p.shell;
        k.list_hover = p.hover;
        k.list_active = p.selected;
        k.list_active_border = p.border_strong;
        k.list_head = p.shell;
        k.table = p.shell;
        k.table_head = p.shell;
        k.table_head_foreground = p.muted;
        k.table_hover = p.hover;
        k.table_active = p.selected;
        k.table_row_border = p.border;
        k.tab_bar = p.shell;
        k.tab_active = p.selected;
        k.tab_active_foreground = p.text;
        k.tab_foreground = p.muted;
        k.sidebar = p.shell;
        k.sidebar_border = p.border;
        k.title_bar = p.shell;
        k.title_bar_border = p.border;
        k.window_border = p.border_strong;
        k.skeleton = p.wash(0.07);
        k.progress_bar = p.accent;
        k.slider_bar = p.accent;
        k.switch = p.wash(0.16);
        k.danger = p.danger;
        k.success = p.success;
        k.warning = p.warning;
        k.chart_bullish = p.success;
        k.chart_bearish = p.danger;
        k.scrollbar = hsla(0., 0., 0., 0.);
        k.scrollbar_thumb = p.text.opacity(if dark { 0.16 } else { 0.20 });
        k.scrollbar_thumb_hover = p.text.opacity(if dark { 0.28 } else { 0.32 });
        k.overlay = if dark { hsla(0., 0., 0., 0.5) } else { hsla(0., 0., 0., 0.2) };
    });
}
