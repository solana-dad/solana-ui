//! The app's primitives, in plain GPUI, in the Linear language of the design
//! brief: 6px controls (buttons, inputs, segmented), 8px cards and panels
//! drawn by a hairline and one step of the surface ladder, 4px chips,
//! sentence-case labels, tabular figures, tooltips as small opaque plates.
//! Never hand-roll one of these in a page: add it here. Colors come from
//! `theme.rs`; the type scale is [`text`].

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use gpui_kit::component::{h_flex, v_flex};

use crate::assets;
use crate::fmt;
use crate::theme::{Pal as _, Palette};
use crate::zoom::px;

/// What a choice calls with the value picked.
pub type OnPick<T> = Rc<dyn Fn(&T, &mut Window, &mut App)>;

pub fn icon(name: &str) -> Svg {
    svg().path(assets::path(name)).flex_none()
}

/// The face of every tooltip, the chart's too: a small opaque plate with a
/// hairline and a weak shadow, 11.5px words. Compact on purpose: 4px above
/// and below a 15px line, 8px at the sides.
pub fn tip_box(p: &Palette) -> Div {
    div()
        .px(px(8.))
        .py(px(4.))
        .rounded(px(6.))
        .bg(p.overlay)
        .border_1()
        .border_color(p.border_strong)
        .shadow(vec![BoxShadow {
            color: hsla(0., 0., 0., if p.dark { 0.40 } else { 0.10 }),
            offset: point(px(0.), px(2.)),
            blur_radius: px(6.),
            spread_radius: px(0.),
            inset: false,
        }])
        .font_family(assets::SANS)
        .text_size(px(11.5))
        .line_height(px(15.))
        .text_color(p.text)
}

/// The width of the right rail of the token and perp desks.
pub const RAIL_W: f32 = 300.;
/// The widest a tooltip grows before its words wrap.
const TIP_MAX_W: f32 = 280.;
/// From the trigger's edge to the plate.
const TIP_GAP: f32 = 6.;
const TIP_ENTER: Duration = Duration::from_millis(140);
/// Gliding from one trigger to its neighbor on the same row.
const TIP_SLIDE: Duration = Duration::from_millis(180);

/// A tooltip's words, a line each.
struct Tip {
    lines: Vec<SharedString>,
    /// The first line says it, the others (a hint, an address's action) are
    /// muted; off for lists, where every line weighs the same.
    heading: bool,
}

/// A line's words, and the keys of a shortcut it ends with: `Close (Ctrl W)`
/// is `Close` and the caps `Ctrl`, `W`.
fn shortcut(line: &str) -> (&str, Option<&str>) {
    let keys = line
        .strip_suffix(')')
        .and_then(|l| l.rsplit_once(" ("))
        .filter(|(_, k)| ["Ctrl", "Shift", "Alt", "Esc", "Enter", "Tab"].iter().any(|m| k.starts_with(m)));
    match keys {
        Some((words, keys)) => (words, Some(keys)),
        None => (line, None),
    }
}

fn tip_keycap(key: &str, p: &Palette) -> Div {
    div()
        .flex_none()
        .h(px(15.))
        .min_w(px(15.))
        .px(px(4.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(3.))
        .bg(p.wash(0.07))
        .border_1()
        .border_color(p.border_strong)
        .text_size(px(10.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(p.muted)
        .child(key.to_string())
}

impl Render for Tip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.pal();
        let heading = self.heading;
        // The margin is the gap to the trigger, on whichever side it lands.
        div().m(px(TIP_GAP)).child(
            tip_box(&p)
                .max_w(px(TIP_MAX_W))
                .flex()
                .flex_col()
                .children(self.lines.iter().enumerate().map(|(i, line)| {
                    let (words, keys) = shortcut(line);
                    h_flex()
                        .gap(px(6.))
                        .when(heading && i > 0, |d| d.text_color(p.muted))
                        .child(div().min_w_0().child(words.to_string()))
                        .when_some(keys, |d, keys| {
                            d.child(h_flex().gap(px(2.)).children(keys.split(' ').map(|k| tip_keycap(k, &p))))
                        })
                })),
        )
    }
}

/// The window's tooltip host, a [`gpui_kit::base::Root`] plugin: one
/// tooltip at a time, anchored on its trigger (above it, below when there
/// is no room), shown after a moment, then at once while the pointer moves
/// from one trigger to the next, gliding along a row.
pub struct Tips {
    overlay: Entity<base::TooltipOverlay>,
    /// The bounds of the trigger shown or asked for, as last painted.
    active: Rc<RefCell<Option<Painted>>>,
}

/// A trigger's bounds, as last painted.
type Painted = Rc<Cell<Bounds<Pixels>>>;

impl Tips {
    pub fn register(cx: &mut App) {
        base::Root::register_plugin::<Tips>(cx, |_, cx| Tips {
            overlay: cx.new(|_| base::TooltipOverlay::new().render_with(tip_motion)),
            active: Rc::default(),
        });
    }

    fn of(window: &Window, cx: &App) -> Option<Entity<Tips>> {
        window.root::<base::Root>().flatten()?.read(cx).plugin::<Tips>()
    }
}

fn tip_motion(view: AnyView, transition: base::TooltipTransition, _: &mut Window, _: &mut App) -> AnyElement {
    use base::animation::{ease_in_out_cubic, ease_out_cubic, EffectTransition};
    let el = div().child(view);
    match transition {
        base::TooltipTransition::Switch { epoch, previous, current } => {
            if (current.origin.y - previous.origin.y).abs() >= gpui_kit::px(10.) {
                return el.into_any_element();
            }
            let dx = current.center().x - previous.center().x;
            EffectTransition::new(TIP_SLIDE)
                .ease(ease_in_out_cubic)
                .slide_x(-dx, gpui_kit::px(0.))
                .apply(el, ElementId::NamedInteger("tip-slide".into(), epoch as u64))
                .into_any_element()
        }
        base::TooltipTransition::Enter { epoch } => EffectTransition::new(TIP_ENTER)
            .ease(ease_out_cubic)
            .slide_y(gpui_kit::px(2.), gpui_kit::px(0.))
            .fade(0., 1.)
            .apply(el, ElementId::NamedInteger("tip-enter".into(), epoch as u64))
            .into_any_element(),
    }
}

impl base::RootPlugin for Tips {}

impl Render for Tips {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let (overlay, active) = (self.overlay.clone(), self.active.clone());
        // A trigger taken away under a still pointer never says it is left:
        // the pointer moving off where it was painted puts its tooltip away.
        let watch = canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                let (overlay, active) = (overlay.clone(), active);
                window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
                    if phase != DispatchPhase::Capture {
                        return;
                    }
                    let left = active.borrow().as_ref().is_some_and(|b| !b.get().contains(&e.position));
                    if left {
                        active.borrow_mut().take();
                        overlay.update(cx, |o, cx| o.request_hide(window, cx));
                    }
                });
            },
        )
        .absolute()
        .size_0();
        div().child(watch).child(self.overlay.clone())
    }
}

/// `.tip(…)` on any element with an id: its tooltip.
pub trait TipExt: StatefulInteractiveElement + ParentElement + Sized {
    /// Plain words: the first line, then in muted what more there is to say
    /// (`address\nclick: open the wallet`). A line ending in a shortcut,
    /// `Close (Ctrl W)`, shows its keys as caps.
    fn tip(self, text: impl Into<SharedString>) -> Self {
        self.tip_lines(text.into(), true)
    }

    /// A list: each line the same.
    fn tip_list(self, text: impl Into<SharedString>) -> Self {
        self.tip_lines(text.into(), false)
    }

    fn tip_lines(self, text: SharedString, heading: bool) -> Self {
        let bounds: Rc<Cell<Bounds<Pixels>>> = Rc::default();
        let painted = bounds.clone();
        let build = move |_: &mut Window, cx: &mut App| -> AnyView {
            let lines = text.split('\n').map(|l| SharedString::from(l.to_string())).collect();
            cx.new(|_| Tip { lines, heading }).into()
        };
        base::ElementExt::on_prepaint(self, move |b, _, _| painted.set(b))
            .on_hover(move |hovered, window, cx| {
                let Some(tips) = Tips::of(window, cx) else { return };
                let (overlay, active) = {
                    let t = tips.read(cx);
                    (t.overlay.clone(), t.active.clone())
                };
                if !*hovered {
                    overlay.update(cx, |o, cx| o.request_hide(window, cx));
                    return;
                }
                // Over a trigger inside another, the inner one's tooltip is
                // the one meant; the outer's hover comes after it.
                let b = bounds.get();
                let inner = active.borrow().as_ref().is_some_and(|a| {
                    let a = a.get();
                    a != b && a.contains(&window.mouse_position()) && b.contains(&a.origin) && b.contains(&a.bottom_right())
                });
                if inner {
                    return;
                }
                *active.borrow_mut() = Some(bounds.clone());
                let build = build.clone();
                overlay.update(cx, |o, cx| o.request_show(base::TooltipRequest::new(b, build), window, cx));
            })
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                if let Some(tips) = Tips::of(window, cx) {
                    let overlay = tips.read(cx).overlay.clone();
                    overlay.update(cx, |o, cx| o.hide(cx));
                }
            })
    }
}

impl<E: StatefulInteractiveElement + ParentElement + Sized> TipExt for E {}

/// A window control: 24×24, radius 6, a 16px icon in the muted text, the
/// text color and one step up the ladder under the pointer.
pub fn tool(id: impl Into<ElementId>, name: &str, label: &str, p: &Palette, enabled: bool) -> Stateful<Div> {
    let (hover, text) = (p.hover, p.text);
    div()
        .id(id)
        .size(px(24.))
        .flex_none()
        .rounded(px(6.))
        .flex()
        .items_center()
        .justify_center()
        .group("tool")
        .occlude()
        .tip(label.to_string())
        .when(enabled, |d| d.cursor_pointer().hover(move |s| s.bg(hover)))
        .child(
            icon(name)
                .size(px(16.))
                .text_color(if enabled { p.muted } else { p.faint.opacity(0.6) })
                .when(enabled, |i| i.group_hover("tool", move |s| s.text_color(text))),
        )
}

/// A 28px icon button for a header.
pub fn header_button(id: impl Into<ElementId>, name: &str, label: &str, p: &Palette) -> Stateful<Div> {
    let (hover, text) = (p.hover, p.text);
    div()
        .id(id)
        .size(px(28.))
        .flex_none()
        .rounded(px(6.))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .group("tool")
        .occlude()
        .hover(move |s| s.bg(hover))
        .tip(label.to_string())
        .child(icon(name).size(px(16.)).text_color(p.muted).group_hover("tool", move |s| s.text_color(text)))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// The one primary action of a view: the accent, its ink letters.
    Solid,
    /// Ghost: muted words, the text color and a step up under the pointer.
    Quiet,
    /// A hairline box, transparent.
    Outlined,
    /// Secondary: a faint wash and a hairline.
    Filled,
    /// A destructive action: a red tint, red words.
    Danger,
}

/// A button's height, on the window's scale.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Size {
    /// 24 tall, 12px words: inside a row or a dense toolbar.
    Xs,
    /// 28 tall, 12.5px: a card's or a toolbar's action.
    Sm,
    /// 32 tall, 13px: the default.
    Md,
    /// 40 tall, 14px: a form's submit, a lone call to action.
    Lg,
}

impl Size {
    fn metrics(self) -> (f32, f32, f32, f32) {
        // height, side padding, words, icon
        match self {
            Size::Xs => (24., 8., 12., 13.),
            Size::Sm => (28., 10., 12.5, 14.),
            Size::Md => (32., 12., 13., 15.),
            Size::Lg => (40., 16., 14., 16.),
        }
    }
}

/// An action button: radius 6, 32 tall, 13px medium.
pub fn button(id: impl Into<ElementId>, label: impl Into<SharedString>, tone: Tone, p: &Palette, enabled: bool) -> Stateful<Div> {
    button_sized(id, label, tone, Size::Md, p, enabled)
}

/// [`button`] at a size of the scale.
pub fn button_sized(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    tone: Tone,
    size: Size,
    p: &Palette,
    enabled: bool,
) -> Stateful<Div> {
    let label: SharedString = label.into();
    button_frame(id, tone, size, p, enabled).child(label)
}

/// [`button`] with a leading icon.
pub fn button_icon(
    id: impl Into<ElementId>,
    name: &str,
    label: impl Into<SharedString>,
    tone: Tone,
    size: Size,
    p: &Palette,
    enabled: bool,
) -> Stateful<Div> {
    let label: SharedString = label.into();
    let (_, _, _, glyph) = size.metrics();
    button_frame(id, tone, size, p, enabled)
        .child(button_glyph(name, glyph, tone, p, enabled))
        .child(label)
}

/// The words' colors of a tone, at rest and under the pointer.
fn tone_ink(tone: Tone, p: &Palette) -> (Hsla, Hsla) {
    match tone {
        Tone::Solid => (p.on_solid, p.on_solid),
        Tone::Quiet => (p.muted, p.text),
        Tone::Outlined | Tone::Filled => (p.text, p.text),
        Tone::Danger => (p.danger, p.danger),
    }
}

/// An icon inside a [`button_frame`]: an svg takes no color from its
/// parent, so it is given the tone's, and follows the button's hover.
pub fn button_glyph(name: &str, size: f32, tone: Tone, p: &Palette, enabled: bool) -> Svg {
    let (rest, over) = tone_ink(tone, p);
    icon(name)
        .size(px(size))
        .text_color(rest)
        .when(enabled, |i| i.group_hover("button", move |s| s.text_color(over)))
}

/// A button's box without its contents: colors by tone, size by scale.
pub fn button_frame(id: impl Into<ElementId>, tone: Tone, size: Size, p: &Palette, enabled: bool) -> Stateful<Div> {
    let (h, pad, words, _) = size.metrics();
    let (fg, hover_fg) = tone_ink(tone, p);
    let (bg, hover_bg, border) = match tone {
        Tone::Solid => (p.solid, p.accent_hover(), None),
        Tone::Quiet => (p.wash(0.), p.hover, None),
        Tone::Outlined => (p.wash(0.), p.hover, Some(p.border_strong)),
        Tone::Filled => (p.wash(0.06), p.wash(0.095), Some(p.border)),
        Tone::Danger => (p.danger.opacity(0.12), p.danger.opacity(0.18), None),
    };
    div()
        .id(id)
        .group("button")
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .gap(px(6.))
        .h(px(h))
        .px(px(pad))
        .rounded(px(6.))
        .text_size(px(words))
        .font_weight(FontWeight::MEDIUM)
        .whitespace_nowrap()
        .bg(bg)
        .text_color(fg)
        .when_some(border, |d, b| d.border_1().border_color(b))
        .when(enabled, |d| {
            d.cursor_pointer()
                .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
        })
        .when(!enabled, |d| d.opacity(0.4))
}

/// A segmented choice (pick a VALUE): 28 tall, a faint track with a
/// hairline, the picked segment a raised plate.
pub fn segmented<T: PartialEq + Clone + 'static>(
    id: impl Into<SharedString>,
    items: Vec<(T, SharedString)>,
    current: &T,
    p: &Palette,
    on: OnPick<T>,
) -> Div {
    let id: SharedString = id.into();
    let mut track = h_flex()
        .h(px(28.))
        .p(px(2.))
        .gap(px(2.))
        .rounded(px(6.))
        .bg(p.wash(0.035))
        .border_1()
        .border_color(p.border)
        .flex_none();
    let plate = segment_plate(p);
    for (i, (value, label)) in items.into_iter().enumerate() {
        let on_it = &value == current;
        let on = Rc::clone(&on);
        let (hover, text) = (p.hover, p.text);
        track = track.child(
            div()
                .id(SharedString::from(format!("{id}-{i}")))
                .h_full()
                .px(px(10.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .whitespace_nowrap()
                .cursor_pointer()
                .occlude()
                .border_1()
                .when(on_it, |d| d.bg(plate).border_color(p.border).text_color(p.text))
                .when(!on_it, |d| {
                    d.text_color(p.muted)
                        .border_color(p.wash(0.))
                        .hover(move |s| s.bg(hover).text_color(text))
                })
                .on_click(move |_, window, cx| on(&value, window, cx))
                .child(label),
        );
    }
    track
}

/// The picked segment's plate: one step up on dark, white on light.
pub fn segment_plate(p: &Palette) -> Hsla {
    if p.dark {
        p.wash(0.09)
    } else {
        p.overlay
    }
}

/// Text tabs over a hairline (switch PANELS): the active one in the text
/// color, underlined, each with what it counts after its name if it counts
/// something.
pub fn tabs<T: PartialEq + Clone + 'static>(
    id: impl Into<SharedString>,
    items: Vec<(T, SharedString, Option<SharedString>)>,
    current: &T,
    p: &Palette,
    on: OnPick<T>,
) -> Div {
    tabs_with(id, items, current, p, on, None)
}

/// [`tabs`], with an element of its own right after the tab at an index.
pub fn tabs_with<T: PartialEq + Clone + 'static>(
    id: impl Into<SharedString>,
    items: Vec<(T, SharedString, Option<SharedString>)>,
    current: &T,
    p: &Palette,
    on: OnPick<T>,
    mut after: Option<(usize, AnyElement)>,
) -> Div {
    let id: SharedString = id.into();
    let mut row = h_flex().gap(px(18.)).h(px(36.)).items_end();
    for (i, (value, label, count)) in items.into_iter().enumerate() {
        let on_it = &value == current;
        let on = Rc::clone(&on);
        let text = p.body;
        row = row.child(
            div()
                .id(SharedString::from(format!("{id}-{i}")))
                .h_full()
                .flex_none()
                .flex()
                .gap(px(6.))
                .items_center()
                .text_size(px(13.))
                .font_weight(FontWeight::MEDIUM)
                .whitespace_nowrap()
                .cursor_pointer()
                .border_b_2()
                .when(on_it, |d| d.text_color(p.text).border_color(p.text))
                .when(!on_it, |d| {
                    d.text_color(p.muted)
                        .border_color(p.wash(0.))
                        .hover(move |s| s.text_color(text))
                })
                .on_click(move |_, window, cx| on(&value, window, cx))
                .child(label)
                .when_some(count, |d, n| d.child(count_chip(n, on_it, p))),
        );
        if after.as_ref().is_some_and(|(at, _)| *at == i) {
            if let Some((_, el)) = after.take() {
                row = row.child(div().h_full().flex_none().flex().items_center().child(el));
            }
        }
    }
    row
}

/// What a tab or a list counts: a 4px chip of tabular figures, brighter
/// when its tab is the active one.
pub fn count_chip(n: impl Into<SharedString>, active: bool, p: &Palette) -> Div {
    div()
        .flex_none()
        .h(px(16.))
        .min_w(px(16.))
        .px(px(4.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.))
        .bg(if active { p.wash(0.10) } else { p.wash(0.06) })
        .text_size(px(10.5))
        .font_weight(FontWeight::MEDIUM)
        .font_features(tabular())
        .text_color(if active { p.text } else { p.muted })
        .child(n.into())
}

/// A card: radius 8, one step up the ladder, a hairline.
pub fn card(p: &Palette) -> Div {
    v_flex()
        .rounded(px(8.))
        .bg(p.wash(0.03))
        .border_1()
        .border_color(p.border)
        .overflow_hidden()
}

/// A card's row: a hairline above every row but the first.
pub fn card_row(first: bool, p: &Palette) -> Div {
    h_flex()
        .mx(px(16.))
        .py(px(12.))
        .min_h(px(56.))
        .gap(px(16.))
        .items_center()
        .when(!first, |d| d.border_t_1().border_color(p.border))
}

/// A section's label: 12px medium, muted, sentence case (never an
/// uppercase eyebrow).
pub fn section_label(text: impl Into<SharedString>, p: &Palette) -> Div {
    div()
        .px(px(8.))
        .text_size(px(12.))
        .line_height(px(16.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(p.muted)
        .child(text.into())
}

/// A field's label, above an input or a choice: 12px medium, muted.
pub fn field_label(text: impl Into<SharedString>, p: &Palette) -> Div {
    div()
        .text_size(px(12.))
        .line_height(px(16.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(p.muted)
        .child(text.into())
}

/// A field's hint or error, under it: 11.5px, faint (or the color given).
pub fn field_hint(text: impl Into<SharedString>, color: Option<Hsla>, p: &Palette) -> Div {
    div()
        .text_size(px(11.5))
        .line_height(px(15.))
        .text_color(color.unwrap_or(p.faint))
        .child(text.into())
}

/// A 1px hairline across, for between groups (not `border_t` by hand).
pub fn separator(p: &Palette) -> Div {
    div().w_full().h(px(1.)).flex_none().bg(p.border)
}

/// A 1px hairline up and down, `h` tall, between items of a row.
pub fn vseparator(h: f32, p: &Palette) -> Div {
    div().w(px(1.)).h(px(h)).flex_none().bg(p.border)
}

/// A neutral chip: radius 4, 18 tall, 11px medium muted words.
pub fn badge(text: impl Into<SharedString>, p: &Palette) -> Div {
    chip_frame()
        .bg(p.wash(0.07))
        .text_color(p.muted)
        .child(text.into())
}

/// A chip in a meaning's color (accent, up, down, warning): its words in
/// the color, on a faint tint of it.
pub fn badge_tone(text: impl Into<SharedString>, color: Hsla) -> Div {
    chip_frame()
        .bg(color.opacity(0.12))
        .text_color(color)
        .child(text.into())
}

/// A chip drawn by a hairline only.
pub fn badge_outline(text: impl Into<SharedString>, p: &Palette) -> Div {
    chip_frame()
        .border_1()
        .border_color(p.border_strong)
        .text_color(p.muted)
        .child(text.into())
}

fn chip_frame() -> Div {
    div()
        .flex_none()
        .h(px(18.))
        .px(px(6.))
        .flex()
        .items_center()
        .rounded(px(4.))
        .text_size(px(11.))
        .font_weight(FontWeight::MEDIUM)
        .whitespace_nowrap()
}

/// A token's face: its initials on a hue of its address (the old app's
/// avatar, without the logo).
pub fn avatar(seed: &str, name: &str, size: f32, p: &Palette) -> Div {
    let h = fmt::hue(seed);
    let (bg, fg) = if p.dark {
        (hsla(h, 0.24, 0.17, 1.), hsla(h, 0.52, 0.74, 1.))
    } else {
        (hsla(h, 0.50, 0.92, 1.), hsla(h, 0.46, 0.34, 1.))
    };
    div()
        .size(px(size))
        .flex_none()
        .rounded(px(size * 0.26))
        .bg(bg)
        .flex()
        .items_center()
        .justify_center()
        .text_size(px((size * 0.38).max(9.)))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(fg)
        .child(fmt::initials(name))
}

/// A change in percent, colored by its sign, in tabular figures.
pub fn change(pct: Option<f64>, p: &Palette) -> Div {
    match pct {
        Some(v) => div().font_features(tabular()).text_color(p.tone(v)).child(fmt::pct(v)),
        None => div().text_color(p.faint).child(fmt::NONE),
    }
}

/// A figure: its label, its value (tabular), a line under it.
pub fn stat(label: impl Into<SharedString>, value: impl Into<SharedString>, sub: Option<SharedString>, p: &Palette) -> Div {
    v_flex()
        .gap(px(2.))
        .min_w(px(0.))
        .child(div().text_size(px(12.)).text_color(p.muted).whitespace_nowrap().child(label.into()))
        .child(
            div()
                .text_size(px(14.))
                .font_weight(FontWeight::MEDIUM)
                .font_features(tabular())
                .text_color(p.text)
                .whitespace_nowrap()
                .child(value.into()),
        )
        .when_some(sub, |d, s| d.child(div().text_size(px(11.5)).font_features(tabular()).text_color(p.faint).child(s)))
}

/// Nothing to show, said once: an icon on a small hairline tile, a title,
/// a line under it. Add the action that fills it with `.child(…)`.
pub fn empty(name: &str, title: impl Into<SharedString>, sub: impl Into<SharedString>, p: &Palette) -> Div {
    let sub: SharedString = sub.into();
    v_flex()
        .w_full()
        .items_center()
        .gap(px(4.))
        .py(px(40.))
        .px(px(20.))
        .child(
            div()
                .size(px(36.))
                .mb(px(8.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(8.))
                .bg(p.wash(0.04))
                .border_1()
                .border_color(p.border)
                .child(icon(name).size(px(18.)).text_color(p.muted)),
        )
        .child(div().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(p.text).child(title.into()))
        .when(!sub.is_empty(), |d| {
            d.child(div().max_w(px(320.)).text_center().text_size(px(12.)).line_height(px(17.)).text_color(p.muted).child(sub))
        })
}

/// Figures of one width, so a column of them lines up.
pub fn tabular() -> FontFeatures {
    FontFeatures(std::sync::Arc::new(vec![("tnum".into(), 1)]))
}

/// A gray bar where a value is coming.
pub fn skeleton(w: f32, h: f32, p: &Palette) -> Div {
    div().w(px(w)).h(px(h)).flex_none().rounded(px(4.)).bg(p.wash(0.06))
}

/// A table's header cell: 12px, muted, sentence case.
pub fn th(text: impl Into<SharedString>, p: &Palette) -> Div {
    div()
        .text_size(px(12.))
        .text_color(p.muted)
        .whitespace_nowrap()
        .child(text.into())
}

/// **A context menu's panel**: a raised card at the pointer that keeps the
/// presses on it to itself. Its rows are [`menu_row`]s, its groups parted
/// by a [`menu_rule`].
pub fn menu_panel(id: impl Into<ElementId>, p: &Palette) -> Stateful<Div> {
    v_flex()
        .id(id)
        .min_w(px(220.))
        .p(px(4.))
        .gap(px(1.))
        .rounded(px(8.))
        .border_1()
        .border_color(p.border_strong)
        .bg(p.overlay)
        .shadow(vec![BoxShadow {
            color: hsla(0., 0., 0., if p.dark { 0.45 } else { 0.12 }),
            offset: point(px(0.), px(6.)),
            blur_radius: px(16.),
            spread_radius: px(-2.),
            inset: false,
        }])
        .font_family(assets::SANS)
        .text_size(px(12.5))
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
}

/// A row of a [`menu_panel`]: its label goes in first, then the keys that
/// do the same, at the far end.
pub fn menu_row(key: &'static str) -> Stateful<Div> {
    h_flex()
        .id(key)
        .flex_none()
        .gap(px(16.))
        .justify_between()
        .h(px(28.))
        .px(px(8.))
        .items_center()
        .rounded(px(4.))
}

/// The hairline between two groups of a [`menu_panel`]'s rows.
pub fn menu_rule(p: &Palette) -> Div {
    div().flex_none().h(px(1.)).mx(px(-4.)).my(px(4.)).bg(p.border)
}

/// **A dialog's scrim**: the window dimmed, the dialog's sheet near its
/// top. Pinned to the window's corner: the desk is not a flex box, and an
/// absolute child without insets sits where the flow would put it. The
/// sheet's top stays put as its content grows or shrinks.
pub fn dialog_scrim(id: impl Into<ElementId>, p: &Palette) -> Stateful<Div> {
    div()
        .id(id)
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .pt(px(72.))
        .pb(px(24.))
        .bg(hsla(0., 0., 0., if p.dark { 0.45 } else { 0.24 }))
        .occlude()
        .flex()
        .items_start()
        .justify_center()
}

/// A dialog's shadow: weak and close, never a glow.
pub fn dialog_shadow(p: &Palette) -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: hsla(0., 0., 0., if p.dark { 0.45 } else { 0.12 }),
        offset: point(px(0.), px(8.)),
        blur_radius: px(24.),
        spread_radius: px(0.),
        inset: false,
    }]
}

/// A live dot: green when live, red when failing, gray otherwise.
pub fn dot(color: Hsla) -> Div {
    div().size(px(6.)).flex_none().rounded_full().bg(color)
}

/// A state's dot, by meaning.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Connected, streaming: the accent.
    Live,
    /// Slow, retrying: warning.
    Degraded,
    /// Failing: danger.
    Down,
    /// Off, unknown: faint.
    Idle,
}

/// [`dot`] in its status's color.
pub fn status_dot(s: Status, p: &Palette) -> Div {
    dot(match s {
        Status::Live => p.accent,
        Status::Degraded => p.warning,
        Status::Down => p.danger,
        Status::Idle => p.faint,
    })
}

/// A key as a cap: `Ctrl`, `K`.
pub fn keycap(key: &str, p: &Palette) -> Div {
    div()
        .flex_none()
        .h(px(18.))
        .min_w(px(18.))
        .px(px(5.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.))
        .bg(p.wash(0.05))
        .border_1()
        .border_color(p.border_strong)
        .font_family(assets::SANS)
        .text_size(px(11.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(p.muted)
        .child(key.to_string())
}

/// A shortcut's caps, `Ctrl Shift T` a cap a key.
pub fn keycaps(keys: &str, p: &Palette) -> Div {
    h_flex().gap(px(3.)).children(keys.split(' ').map(|k| keycap(k, p)))
}

/// A feed whose tape the server refused: said in two words, why in the
/// tooltip.
pub fn live_off(id: impl Into<ElementId>, why: String, p: &Palette) -> Stateful<Div> {
    h_flex()
        .id(id)
        .flex_none()
        .gap(px(6.))
        .items_center()
        .text_size(px(12.))
        .text_color(p.muted)
        .tip(why)
        .child(dot(p.faint))
        .child("Live off")
}

/// A checkbox's box: the accent and a check when on, a hairline when off.
pub fn check(on: bool, p: &Palette) -> Div {
    div()
        .size(px(14.))
        .flex_none()
        .rounded(px(4.))
        .flex()
        .items_center()
        .justify_center()
        .when(on, |d| d.bg(p.accent).child(icon("check").size(px(10.)).text_color(p.accent_ink)))
        .when(!on, |d| d.bg(p.wash(0.03)).border_1().border_color(p.hairline(0.16)))
}

/// The frame of a text field that holds a borderless gpui-component
/// `Input` (`.appearance(false)`): 32 tall, radius 6, a faint wash and a
/// hairline, the accent outline while it has the keys.
pub fn field_frame(focused: bool, p: &Palette) -> Div {
    let edge = p.hairline(0.10);
    div()
        .w_full()
        .h(px(32.))
        .px(px(10.))
        .flex()
        .items_center()
        .gap(px(8.))
        .rounded(px(6.))
        .bg(if p.dark { p.wash(0.035) } else { p.overlay })
        .border_1()
        .border_color(if focused { p.focus() } else { edge })
        .when(!focused, |d| d.hover(move |s| s.border_color(edge.opacity(1.6))))
}

/// Whether a text field has the keys.
pub fn has_focus(input: &Entity<component::input::InputState>, window: &Window, cx: &App) -> bool {
    input.read(cx).focus_handle(cx).is_focused(window)
}

/// How long a copy's tick stays on its button.
const COPIED_FOR: Duration = Duration::from_millis(1400);

thread_local! {
    /// The button copied from last and when: it shows a tick for a moment.
    static COPIED: RefCell<Option<(SharedString, Instant)>> = const { RefCell::new(None) };
}

/// `text` on the clipboard, and a tick on the button under `key` (never the
/// text itself: it may be a secret) until [`COPIED_FOR`] has gone by.
pub fn copy(key: impl Into<SharedString>, text: String, window: &mut Window, cx: &mut App) {
    cx.write_to_clipboard(ClipboardItem::new_string(text));
    COPIED.set(Some((key.into(), Instant::now())));
    // Kept parts too: the button may be in one.
    window.refresh();
    window
        .spawn(cx, async move |cx| {
            cx.background_executor().timer(COPIED_FOR).await;
            let _ = cx.update(|window, _| window.refresh());
        })
        .detach();
}

/// Whether the button under `key` was copied from a moment ago.
pub fn copied(key: &str) -> bool {
    COPIED.with_borrow(|c| c.as_ref().is_some_and(|(k, at)| k == key && at.elapsed() < COPIED_FOR))
}

/// A copy's icon: the copy glyph, or a tick just after.
pub fn copy_icon(copied: bool, size: f32, idle: Hsla, p: &Palette) -> Svg {
    icon(if copied { "check" } else { "copy" })
        .size(px(size))
        .text_color(if copied { p.up() } else { idle })
}

/// A "Copy" button: "Copied" and a tick for a moment after.
pub fn copy_button(id: impl Into<ElementId>, key: &str, tone: Tone, p: &Palette) -> Stateful<Div> {
    if copied(key) {
        let ink = if tone == Tone::Solid { p.on_solid } else { p.up() };
        button(id, "Copied", tone, p, true).child(icon("check").size(px(13.)).text_color(ink))
    } else {
        button(id, "Copy", tone, p, true)
    }
}

/// A key the trader may copy: its short form, the whole of it in the
/// tooltip, copied on click.
pub fn copy_key(id: &'static str, key: &str, head: usize, p: &Palette) -> Stateful<Div> {
    let full = key.to_string();
    let mark: SharedString = format!("{id}:{key}").into();
    let done = copied(&mark);
    let hover = p.text;
    div()
        .id(id)
        .flex()
        .items_center()
        .gap(px(4.))
        .font_family(assets::MONO)
        .text_size(px(11.5))
        .text_color(p.muted)
        .cursor_pointer()
        .hover(move |s| s.text_color(hover))
        .tip(format!("{full}\nclick to copy"))
        .on_click(move |_, window, cx| copy(mark.clone(), full.clone(), window, cx))
        .child(fmt::short_key(key, head, head))
        .child(copy_icon(done, 11., p.faint, p))
}
