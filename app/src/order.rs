//! The order panels' pieces, the token's (`trade.rs`) and the perp's
//! (`perp_trade.rs`), laid out as the old web app's trading panel
//! (`trade-ui`'s `TradingPanel`): the side as a pill whose fill slides, the
//! order's kind beside what the wallets hold, the amount with what it
//! counts, numbered sets of quick amounts in a grid of eight, the slippage
//! and the fee as chips, one big button. Drawn in the window's pieces (`ui.rs`).
//!
//! The quick amounts are kept in the prefs: five sets for the token panel
//! (buys in SOL, buys in dollars, sells in percent) and one for the perp
//! panel's collateral. A value is a figure, or a range `0.01-0.05` drawn
//! from at each click. Edited in place, in eight fields both panels share.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::rc::Rc;
use std::time::Duration;

use dad_desktop_engine::WSOL;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{h_flex, v_flex, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde::{Deserialize, Serialize};

use crate::shell::Desk;
use crate::theme::Palette;
use crate::trade::Side;
use crate::ui::{self, OnPick, TipExt as _};
use crate::zoom::px;

/// The quick amounts of a grid.
pub const QUICK: usize = 8;
/// The token panel's numbered sets of them.
pub const SETS: usize = 5;
/// The side's fill, sliding over.
const SLIDE: Duration = Duration::from_millis(150);

const BUY_SOL: [[&str; QUICK]; SETS] = [
    ["0.01", "0.05", "0.1", "0.5", "1", "2", "5", "10"],
    ["0.001", "0.01", "0.05", "0.1", "0.25", "0.5", "1", "2"],
    ["0.1", "0.5", "1", "5", "10", "25", "50", "100"],
    ["0.05", "0.25", "0.5", "1", "2.5", "5", "10", "25"],
    ["0.005", "0.05", "0.5", "5", "0.01", "0.1", "1", "10"],
];
const BUY_USD: [[&str; QUICK]; SETS] = [
    ["5", "10", "25", "50", "100", "250", "500", "1000"],
    ["1", "5", "10", "20", "50", "100", "200", "500"],
    ["25", "50", "100", "250", "500", "1000", "2500", "5000"],
    ["10", "25", "50", "100", "250", "500", "1000", "2500"],
    ["2", "10", "50", "250", "5", "25", "100", "500"],
];
const SELL: [[&str; QUICK]; SETS] = [
    ["10", "25", "50", "75", "100", "20", "40", "60"],
    ["5", "10", "25", "50", "75", "100", "33", "66"],
    ["25", "50", "75", "90", "100", "20", "40", "60"],
    ["10", "20", "40", "60", "80", "100", "25", "75"],
    ["20", "33", "50", "66", "80", "100", "10", "90"],
];
/// The perp panel's quick collaterals, in dollars.
pub const PERP_QUICK: [&str; QUICK] = ["10", "25", "50", "100", "250", "500", "1000", "2500"];

/// A set of the token panel's quick amounts: buys in SOL, buys in dollars
/// (USDC, USDT), sells in percent of what each wallet holds.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct PresetSet {
    pub buy_sol: Vec<String>,
    pub buy_usd: Vec<String>,
    pub sell: Vec<String>,
}

impl Default for PresetSet {
    fn default() -> Self {
        set(0)
    }
}

fn owned(values: &[&str; QUICK]) -> Vec<String> {
    values.iter().map(|s| s.to_string()).collect()
}

fn set(i: usize) -> PresetSet {
    PresetSet {
        buy_sol: owned(&BUY_SOL[i]),
        buy_usd: owned(&BUY_USD[i]),
        sell: owned(&SELL[i]),
    }
}

pub fn default_sets() -> Vec<PresetSet> {
    (0..SETS).map(set).collect()
}

/// Values as kept, made whole: eight of them, one that does not read back
/// to its default.
pub fn clean_quick(values: Vec<String>, defaults: &[&str; QUICK]) -> Vec<String> {
    (0..QUICK)
        .map(|i| match values.get(i) {
            Some(v) if valid(v) => v.clone(),
            _ => defaults[i].to_string(),
        })
        .collect()
}

/// The sets as kept, made whole: five of them, eight values each.
pub fn clean_sets(sets: Vec<PresetSet>) -> Vec<PresetSet> {
    (0..SETS)
        .map(|i| {
            let s = sets.get(i).cloned().unwrap_or_else(|| set(i));
            PresetSet {
                buy_sol: clean_quick(s.buy_sol, &BUY_SOL[i]),
                buy_usd: clean_quick(s.buy_usd, &BUY_USD[i]),
                sell: clean_quick(s.sell, &SELL[i]),
            }
        })
        .collect()
}

/// A value's bounds: `0.5` alone, or the range `0.01-0.05`, low under high.
fn bounds(v: &str) -> Option<(f64, Option<f64>)> {
    let num = |s: &str| {
        s.trim()
            .trim_end_matches('%')
            .trim()
            .replace(',', ".")
            .parse::<f64>()
            .ok()
            .filter(|x| x.is_finite() && *x > 0.)
    };
    match v.split_once('-') {
        Some((lo, hi)) => {
            let (lo, hi) = (num(lo)?, num(hi)?);
            (hi > lo).then_some((lo, Some(hi)))
        }
        None => Some((num(v)?, None)),
    }
}

pub fn valid(v: &str) -> bool {
    bounds(v).is_some()
}

/// A value as kept: no blanks, no percent sign, a point for the decimals.
pub fn normalize(v: &str) -> String {
    v.chars().filter(|c| !c.is_whitespace() && *c != '%').collect::<String>().replace(',', ".")
}

/// The figure a click trades: the value, or one drawn in its range, with as
/// many decimals as its bounds have.
pub fn draw(v: &str) -> Option<String> {
    let (lo, hi) = bounds(v)?;
    let v = normalize(v);
    let Some(hi) = hi else { return Some(v) };
    let decimals = v.split('-').map(|s| s.split_once('.').map_or(0, |(_, f)| f.len())).max().unwrap_or(0);
    let r = RandomState::new().build_hasher().finish() as f64 / u64::MAX as f64;
    Some(format!("{:.*}", decimals, lo + r * (hi - lo)))
}

/// A value on its button: a sell's in percent.
pub fn label(v: &str, percent: bool) -> String {
    let v = normalize(v);
    if percent {
        format!("{v}%")
    } else {
        v
    }
}

/// Which quick amounts the shared fields are editing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresetTarget {
    Buy { set: usize, usd: bool },
    Sell { set: usize },
    Perp,
}

impl PresetTarget {
    pub fn token(self) -> bool {
        self != PresetTarget::Perp
    }
}

impl Desk {
    /// The quick amounts of `t`, as kept.
    pub fn quick_values(&self, t: PresetTarget) -> Vec<String> {
        match t {
            PresetTarget::Buy { set, usd: false } => self.prefs.presets[set].buy_sol.clone(),
            PresetTarget::Buy { set, usd: true } => self.prefs.presets[set].buy_usd.clone(),
            PresetTarget::Sell { set } => self.prefs.presets[set].sell.clone(),
            PresetTarget::Perp => self.prefs.perp_quick.clone(),
        }
    }

    fn quick_slot(&mut self, t: PresetTarget, i: usize) -> Option<&mut String> {
        let values = match t {
            PresetTarget::Buy { set, usd: false } => &mut self.prefs.presets[set].buy_sol,
            PresetTarget::Buy { set, usd: true } => &mut self.prefs.presets[set].buy_usd,
            PresetTarget::Sell { set } => &mut self.prefs.presets[set].sell,
            PresetTarget::Perp => &mut self.prefs.perp_quick,
        };
        values.get_mut(i)
    }

    /// The token panel's quick amounts for its side and its counter.
    pub fn token_target(&self) -> PresetTarget {
        let set = self.prefs.preset.min(SETS - 1);
        match self.trade.side {
            Side::Buy => PresetTarget::Buy { set, usd: self.trade.counter != WSOL },
            Side::Sell => PresetTarget::Sell { set },
        }
    }

    /// The shared fields onto `t`'s quick amounts, what they held kept
    /// first; `None` puts them away.
    pub fn edit_presets(&mut self, t: Option<PresetTarget>, window: &mut Window, cx: &mut Context<Self>) {
        if self.preset_edit.is_some() {
            for i in 0..QUICK {
                self.commit_preset(i, window, cx);
            }
        }
        self.preset_edit = t;
        if let Some(t) = t {
            let values = self.quick_values(t);
            for (f, v) in self.preset_fields.clone().iter().zip(values) {
                f.update(cx, |s, cx| s.set_value(v, window, cx));
            }
        }
        cx.notify();
    }

    /// The token panel's side, set or counter moved while its quick amounts
    /// are edited: the fields follow.
    pub fn retarget_presets(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.preset_edit.is_some_and(|t| t.token() && t != self.token_target()) {
            self.edit_presets(Some(self.token_target()), window, cx);
        }
    }

    /// Field `i` kept, when it reads; else it shows the value kept again.
    pub fn commit_preset(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(t) = self.preset_edit else { return };
        let field = self.preset_fields[i].clone();
        let typed = normalize(&field.read(cx).value());
        let Some(slot) = self.quick_slot(t, i) else { return };
        if valid(&typed) {
            if *slot != typed {
                *slot = typed;
                self.prefs.save();
            }
        } else {
            let kept = slot.clone();
            field.update(cx, |s, cx| s.set_value(kept, window, cx));
        }
    }

    /// Another set of quick amounts in use.
    pub fn pick_set(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let i = i.min(SETS - 1);
        if i != self.prefs.preset {
            self.prefs.preset = i;
            self.prefs.save();
            self.retarget_presets(window, cx);
        }
        cx.notify();
    }
}

/// The text on a fill of the palette's up and down.
pub fn on_tone(p: &Palette) -> Hsla {
    if p.dark {
        gpui_kit::black()
    } else {
        gpui_kit::white()
    }
}

/// The side as the two halves of a pill, the one picked filled in its
/// color. The fill slides over as the side changes: `flips` counts the
/// changes, and at none it stands.
pub fn side_switch<T: PartialEq + Clone + 'static>(
    id: &'static str,
    sides: [(T, &'static str, Hsla); 2],
    current: &T,
    flips: u32,
    p: &Palette,
    on: OnPick<T>,
) -> Div {
    let right = sides[1].0 == *current;
    let to = if right { 0.5 } else { 0. };
    // The side picked: a thumb washed in its color, its word in it; the
    // solid fill is the big button's alone.
    let tone = if right { sides[1].2 } else { sides[0].2 };
    let fill = div()
        .absolute()
        .top_0()
        .bottom_0()
        .w(relative(0.5))
        .rounded(px(6.))
        .bg(tone.opacity(if p.dark { 0.16 } else { 0.12 }))
        .border_1()
        .border_color(tone.opacity(0.28));
    let fill = if flips == 0 {
        fill.left(relative(to)).into_any_element()
    } else {
        let from = 0.5 - to;
        fill.with_animation(
            SharedString::from(format!("{id}-slide-{flips}")),
            Animation::new(SLIDE).with_easing(ease_in_out),
            move |d, t| d.left(relative(from + (to - from) * t)),
        )
        .into_any_element()
    };
    let mut track = div().relative().size_full().flex().child(fill);
    for (i, (value, label, color)) in sides.into_iter().enumerate() {
        let on_it = value == *current;
        let on = Rc::clone(&on);
        let text = p.text;
        track = track.child(
            div()
                .id((id, i))
                .flex_1()
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .text_size(px(13.))
                .font_weight(FontWeight::MEDIUM)
                .cursor_pointer()
                .when(on_it, |d| d.text_color(color))
                .when(!on_it, |d| d.text_color(p.muted).hover(move |s| s.text_color(text)))
                .on_click(move |_, window, cx| on(&value, window, cx))
                .child(label),
        );
    }
    div()
        .h(px(34.))
        .flex_none()
        .p(px(2.))
        .rounded(px(8.))
        .bg(p.wash(0.04))
        .border_1()
        .border_color(p.border)
        .child(track)
}

/// The order's kinds as small words, the one picked underlined.
pub fn kind_tabs<T: PartialEq + Clone + 'static>(
    id: &'static str,
    items: Vec<(T, &'static str)>,
    current: &T,
    p: &Palette,
    on: OnPick<T>,
) -> Div {
    let mut row = h_flex().gap(px(14.)).h(px(26.)).items_end();
    for (i, (value, label)) in items.into_iter().enumerate() {
        let on_it = value == *current;
        let on = Rc::clone(&on);
        let text = p.text;
        row = row.child(
            div()
                .id((id, i))
                .h_full()
                .flex()
                .items_center()
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .border_b_2()
                .cursor_pointer()
                .when(on_it, |d| d.text_color(p.text).border_color(p.text))
                .when(!on_it, |d| {
                    d.text_color(p.muted).border_color(p.wash(0.)).hover(move |s| s.text_color(text))
                })
                .on_click(move |_, window, cx| on(&value, window, cx))
                .child(label),
        );
    }
    row
}

/// The wallets that trade, counted, and what they hold of what the order
/// spends, with its face.
pub fn wallet_pill(id: &'static str, count: usize, figure: String, face: AnyElement, p: &Palette) -> Stateful<Div> {
    h_flex()
        .id(id)
        .flex_none()
        .h(px(24.))
        .px(px(8.))
        .gap(px(6.))
        .items_center()
        .rounded(px(6.))
        .bg(p.wash(0.05))
        .border_1()
        .border_color(p.border)
        .text_size(px(12.))
        .font_features(ui::tabular())
        .child(ui::icon("wallet").size(px(12.)).text_color(p.muted))
        .child(div().font_weight(FontWeight::MEDIUM).text_color(p.text).child(count.to_string()))
        .child(ui::vseparator(12., p))
        .child(div().text_color(p.text).child(figure))
        .child(face)
}

/// The amount's field: its word, the input, and at the right what it counts.
/// `focused`: the input has the keyboard, and the box an accent outline.
pub fn amount_field(id: &'static str, word: &'static str, input: Input, unit: impl IntoElement, focused: bool, p: &Palette) -> Stateful<Div> {
    let edge = p.hairline(0.10);
    h_flex()
        .id(id)
        .h(px(44.))
        .pl(px(12.))
        .pr(px(7.))
        .gap(px(10.))
        .items_center()
        .rounded(px(8.))
        // The input frame's own face (`ui::field_frame`), taller.
        .bg(if p.dark { p.wash(0.035) } else { p.overlay })
        .border_1()
        .border_color(if focused { p.focus() } else { edge })
        .when(!focused, |d| d.hover(move |s| s.border_color(edge.opacity(1.6))))
        .font_features(ui::tabular())
        .child(div().flex_none().text_size(px(12.)).text_color(p.muted).child(word))
        .child(div().flex_1().min_w_0().child(input.appearance(false).large()))
        .child(unit)
}

/// What an amount counts, as a chip that turns it over: a face, a name, the
/// two arrows. The face says what it is, so it has no name.
pub fn unit_chip(id: &'static str, face: AnyElement, p: &Palette) -> Stateful<Div> {
    let hover = p.wash(0.11);
    h_flex()
        .id(id)
        .flex_none()
        .h(px(28.))
        .px(px(8.))
        .gap(px(6.))
        .items_center()
        .rounded(px(6.))
        .bg(p.wash(0.06))
        .text_size(px(12.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(p.text)
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .child(face)
        .child(ui::icon("arrow-up-down").size(px(12.)).text_color(p.muted))
}

/// Over the grid: the numbered sets, when there are some, else `word`; and
/// the pencil that edits the amounts (a tick while they are edited).
pub fn quick_head(
    sets: Option<usize>,
    word: &'static str,
    editing: bool,
    p: &Palette,
    on_set: OnPick<usize>,
    on_edit: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    let mut row = h_flex().gap(px(4.)).items_center();
    match sets {
        Some(current) => {
            for i in 0..SETS {
                let on_it = i == current;
                let on = Rc::clone(&on_set);
                let (hover, text) = (p.hover, p.text);
                row = row.child(
                    div()
                        .id(("quick-set", i))
                        .flex_1()
                        .h(px(22.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(4.))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .font_features(ui::tabular())
                        .cursor_pointer()
                        .when(on_it, |d| d.bg(p.selected).text_color(p.text))
                        .when(!on_it, |d| d.text_color(p.faint).hover(move |s| s.bg(hover).text_color(text)))
                        .tip(format!("Set {}", i + 1))
                        .on_click(move |_, window, cx| on(&i, window, cx))
                        .child((i + 1).to_string()),
                );
            }
        }
        None => {
            row = row.child(div().flex_1().text_size(px(12.)).text_color(p.muted).child(word));
        }
    }
    let hover = p.hover;
    row.child(
        div()
            .id("quick-edit")
            .flex_none()
            .size(px(22.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .cursor_pointer()
            .when(editing, |d| d.bg(p.accent_wash))
            .when(!editing, |d| d.hover(move |s| s.bg(hover)))
            .tip(if editing {
                "Done\nan amount, or a range drawn from at each click: 0.01-0.05"
            } else {
                "Edit the quick amounts"
            })
            .on_click(on_edit)
            .child(
                ui::icon(if editing { "check" } else { "pencil" })
                    .size(px(12.))
                    .text_color(if editing { p.text } else { p.muted }),
            ),
    )
}

/// A quick amount's button, in the color of what it does.
pub fn quick_button(id: (&'static str, usize), label: String, color: Hsla, enabled: bool, p: &Palette) -> Stateful<Div> {
    let range = label.contains('-');
    div()
        .id(id)
        .flex_1()
        .min_w_0()
        .h(px(30.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .bg(p.wash(0.04))
        .border_1()
        .border_color(p.border.opacity(0.7))
        .text_size(px(if range { 11. } else { 12. }))
        .font_weight(FontWeight::MEDIUM)
        .font_features(ui::tabular())
        // Its color says what a click does; greyed while a click does nothing.
        .when(enabled, |d| {
            d.text_color(color)
                .cursor_pointer()
                .hover(move |s| s.bg(color.opacity(0.10)).border_color(color.opacity(0.40)))
        })
        .when(!enabled, |d| d.text_color(p.faint))
        .child(div().truncate().child(label))
}

/// A quick amount's field, while they are edited.
pub fn quick_field(input: &Entity<InputState>, color: Hsla, p: &Palette) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .h(px(30.))
        .px(px(4.))
        .flex()
        .items_center()
        .rounded(px(6.))
        .bg(p.wash(0.06))
        .border_1()
        .border_color(color.opacity(0.5))
        .font_features(ui::tabular())
        .child(snug(Input::new(input)).flex_1())
}

/// Eight cells, two rows of four.
pub fn quick_grid(cells: Vec<AnyElement>) -> Div {
    let mut grid = v_flex().gap(px(4.));
    let mut cells = cells.into_iter().peekable();
    while cells.peek().is_some() {
        grid = grid.child(h_flex().gap(px(4.)).children(cells.by_ref().take(4)));
    }
    grid
}

/// A setting of the order as a small chip: its icon, its field `w` wide,
/// its unit (a word, or a face). Narrow: the field is no wider than its figures.
pub fn setting_chip(id: &'static str, icon: &str, input: Input, w: f32, unit: AnyElement, p: &Palette) -> Stateful<Div> {
    h_flex()
        .id(id)
        .flex_none()
        .h(px(28.))
        .px(px(6.))
        .gap(px(4.))
        .items_center()
        .rounded(px(6.))
        .bg(p.wash(0.04))
        .border_1()
        .border_color(p.border)
        .font_features(ui::tabular())
        .child(ui::icon(icon).size(px(12.)).text_color(p.faint))
        .child(snug(input).w(px(w)))
        .child(unit)
}

/// A unit that is a word, small and muted, for `setting_chip`.
pub fn unit_word(word: &'static str, p: &Palette) -> AnyElement {
    div().text_size(px(11.5)).text_color(p.muted).child(word).into_any_element()
}

/// A small input in a chip or a cell: its own 8px sides mostly eaten, so
/// the place it is given is nearly all for its figures.
fn snug(input: Input) -> Div {
    div()
        .flex()
        .min_w_0()
        .child(div().flex_1().min_w_0().mx(px(-6.)).child(input.appearance(false).small()))
}

/// A choice over the whole width, each value an equal part of the track.
pub fn fill_segmented<T: PartialEq + Clone + 'static>(
    id: &'static str,
    items: Vec<(T, String)>,
    current: &T,
    p: &Palette,
    on: OnPick<T>,
) -> Div {
    let mut track = h_flex()
        .h(px(28.))
        .p(px(2.))
        .gap(px(2.))
        .rounded(px(6.))
        .bg(p.wash(0.035))
        .border_1()
        .border_color(p.border);
    let plate = ui::segment_plate(p);
    for (i, (value, label)) in items.into_iter().enumerate() {
        let on_it = value == *current;
        let on = Rc::clone(&on);
        let (hover, text) = (p.hover, p.text);
        track = track.child(
            div()
                .id((id, i))
                .flex_1()
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .text_size(px(12.))
                .font_weight(FontWeight::MEDIUM)
                .font_features(ui::tabular())
                .cursor_pointer()
                .border_1()
                .when(on_it, |d| d.bg(plate).border_color(p.border).text_color(p.text))
                .when(!on_it, |d| {
                    d.text_color(p.muted).border_color(p.wash(0.)).hover(move |s| s.bg(hover).text_color(text))
                })
                .on_click(move |_, window, cx| on(&value, window, cx))
                .child(label),
        );
    }
    track
}

/// The big button: filled in `color` when it acts, washed and muted when
/// it does not (its words say why, or how the order is doing).
pub fn submit(id: &'static str, label: String, color: Option<Hsla>, p: &Palette) -> Stateful<Div> {
    div()
        .id(id)
        .w_full()
        .h(px(40.))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(px(8.))
        .text_size(px(13.5))
        .font_weight(FontWeight::MEDIUM)
        .font_features(ui::tabular())
        .map(|d| match color {
            Some(c) => d
                .bg(c)
                .text_color(on_tone(p))
                .cursor_pointer()
                .hover(move |s| s.bg(c.opacity(0.88))),
            // Not a button while it does nothing: its words say why.
            None => d.bg(p.wash(0.03)).border_1().border_color(p.border).text_color(p.muted),
        })
        .child(div().truncate().px(px(14.)).child(label))
}

/// A figure under the fields: its word, its value.
pub fn figure(k: impl Into<SharedString>, v: impl Into<SharedString>, color: Hsla, p: &Palette) -> Div {
    h_flex()
        .justify_between()
        .gap(px(8.))
        .text_size(px(12.))
        .child(div().flex_none().text_color(p.muted).child(k.into()))
        .child(div().min_w_0().truncate().text_color(color).font_features(ui::tabular()).child(v.into()))
}

#[cfg(test)]
mod tests {
    use super::{clean_sets, draw, valid, PresetSet, BUY_SOL, QUICK, SETS};

    #[test]
    fn a_quick_amount_is_a_figure_or_a_range() {
        assert!(valid("0.5"));
        assert!(valid("25%"));
        assert!(valid("0.01-0.05"));
        assert!(!valid("0.05-0.01"), "low under high");
        assert!(!valid("0"));
        assert!(!valid("abc"));
        assert_eq!(draw("0,5"), Some("0.5".into()));
        for _ in 0..50 {
            let v: f64 = draw("0.01-0.05").unwrap().parse().unwrap();
            assert!((0.01..=0.05).contains(&v), "{v}");
            let pct: f64 = draw("20-40").unwrap().parse().unwrap();
            assert!((20. ..=40.).contains(&pct) && pct.fract() == 0., "{pct}");
        }
    }

    #[test]
    fn kept_sets_are_made_whole() {
        let sets = clean_sets(vec![PresetSet { buy_sol: vec!["1".into(), "nope".into()], ..PresetSet::default() }]);
        assert_eq!(sets.len(), SETS);
        assert_eq!(sets[0].buy_sol[0], "1");
        assert_eq!(sets[0].buy_sol[1], BUY_SOL[0][1], "what does not read goes back");
        assert!(sets.iter().all(|s| s.buy_sol.len() == QUICK && s.buy_usd.len() == QUICK && s.sell.len() == QUICK));
    }
}
