//! Port of raze-charts `src/engine/plotScale.ts`.
//!
//! Price/time scale math for the finance widget (bar-index x, display-space y).

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};

use chrono::{Datelike, TimeZone, Timelike, Utc};

use crate::core::context::IndexRange;
use crate::engine::layout::MAX_BAR_SPACING;
use crate::types::{Bar, LibrarySymbolInfo};
use crate::util::format::{
    decimals_from_pricescale, format_compact_price, format_price_fixed, PriceFormatFn, MAX_PRICE_DECIMALS,
};
use crate::util::resolution::parse_resolution;

pub const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

const SEC: f64 = 1000.;
const MIN_MS: f64 = 60_000.;
const HR: f64 = 3_600_000.;
const DAY_MS: f64 = 86_400_000.;
pub const NICE_TIME_STEPS: [f64; 19] = [
    SEC,
    5. * SEC,
    15. * SEC,
    30. * SEC,
    MIN_MS,
    5. * MIN_MS,
    15. * MIN_MS,
    30. * MIN_MS,
    HR,
    2. * HR,
    3. * HR,
    6. * HR,
    12. * HR,
    DAY_MS,
    7. * DAY_MS,
    14. * DAY_MS,
    30. * DAY_MS,
    90. * DAY_MS,
    365. * DAY_MS,
];

/// How a scale that belongs to a chart prints prices: the chart's formatter
/// and the symbol's tick. The TypeScript reads them off the `context` a
/// finance view carries; a bare scale has none and prints with the built-in
/// formatter at pricescale 100.
#[derive(Debug, Clone)]
pub struct ScalePriceFormat {
    pub format_price: PriceFormatFn,
    pub pricescale: Option<f64>,
    pub minmov: Option<f64>,
    pub locale: String,
}

impl ScalePriceFormat {
    pub fn new(format_price: PriceFormatFn, info: Option<&LibrarySymbolInfo>, locale: &str) -> ScalePriceFormat {
        ScalePriceFormat {
            format_price,
            pricescale: info.map(|i| i.pricescale),
            minmov: info.map(|i| i.minmov),
            locale: locale.to_string(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct PlotScale {
    pub plot_l: f64,
    pub plot_t: f64,
    pub plot_w: f64,
    pub plot_h: f64,
    pub price_min: f64,
    pub price_max: f64,
    pub pct_base: f64,
    pub visible_range: IndexRange,
    pub percent_scale: bool,
    pub log_scale: bool,
    /// Log scale was requested, but the visible data (or the manual price
    /// range) reaches zero or below, so the scale maps prices linearly
    /// instead. Copy it from [`auto_fit_price_range`]'s result.
    pub log_fallback: bool,
    /// The chart's formatter and the symbol's tick (the TS `context`).
    pub price_format: Option<ScalePriceFormat>,
}

/// `true` when prices map through log10 (log requested, not overridden by percent or the fallback).
pub fn is_log_scale(s: &PlotScale) -> bool {
    s.log_scale && !s.percent_scale && !s.log_fallback
}

pub fn bar_spacing(s: &PlotScale) -> f64 {
    let span = s.visible_range.to - s.visible_range.from;
    if span <= 0. {
        return MAX_BAR_SPACING;
    }
    s.plot_w / span
}

pub fn x_for_index(s: &PlotScale, i: f64) -> f64 {
    s.plot_l + (i - s.visible_range.from + 0.5) * bar_spacing(s)
}

pub fn index_for_x(s: &PlotScale, x: f64) -> f64 {
    s.visible_range.from + (x - s.plot_l) / bar_spacing(s) - 0.5
}

fn has_percent_base(s: &PlotScale) -> bool {
    s.pct_base != 0. && s.pct_base.is_finite()
}

pub fn to_display(s: &PlotScale, price: f64) -> f64 {
    if s.percent_scale {
        // Divide by |base| so a negative base (spreads, P&L) keeps "up is up".
        return if has_percent_base(s) { (price - s.pct_base) / s.pct_base.abs() * 100. } else { 0. };
    }
    if is_log_scale(s) {
        return if price > 0. { price.log10() } else { f64::MIN_POSITIVE.log10() };
    }
    price
}

pub fn from_display(s: &PlotScale, d: f64) -> f64 {
    if s.percent_scale {
        return if has_percent_base(s) { s.pct_base + s.pct_base.abs() * (d / 100.) } else { 0. };
    }
    if is_log_scale(s) {
        return 10f64.powf(d);
    }
    d
}

/// `a || b` on numbers: `b` when `a` is 0 or NaN.
fn or_one(r: f64) -> f64 {
    if r == 0. || r.is_nan() {
        1.
    } else {
        r
    }
}

pub fn y_for_price(s: &PlotScale, p: f64) -> f64 {
    let d = to_display(s, p);
    let r = or_one(s.price_max - s.price_min);
    s.plot_t + (s.price_max - d) / r * s.plot_h
}

pub fn price_for_y(s: &PlotScale, y: f64) -> f64 {
    let r = or_one(s.price_max - s.price_min);
    let d = s.price_max - (y - s.plot_t) / s.plot_h * r;
    from_display(s, d)
}

// ── Price axis grid ─────────────────────────────────────────────────────────
//
// One "grid" per scale state decides the tick prices and the single fixed
// precision every label on the axis uses (ticks, crosshair, last-price and
// order tags), so one column never mixes "0.0000182" with "0.00001738".
//
// - Ticks are multiples of the symbol's min tick (`minmov / pricescale`), so
//   a 0.25-tick future never shows 4,500.10. Labels round to the min tick.
// - When fewer than two tradable prices are visible (a zoomed-in axis, or a
//   feed whose pricescale is coarser than its prices), ticks fall back to
//   plain 1/2/5 steps and the label precision rises to fit the step, so the
//   labels stay distinct instead of all reading "0.00".
// - Log scale picks decade-aware round prices (1, 2, 5 × 10ⁿ and finer
//   subdivisions) at least LOG_TICK_MIN_SPACING px apart.

/// Target pixel spacing that sets the linear tick count (`plotH / 56`).
const LINEAR_TICK_SPACING: f64 = 56.;
/// Minimum pixel distance between two log-scale ticks.
pub const LOG_TICK_MIN_SPACING: f64 = 40.;
/// Most ticks a single log gap may be split into before the search stops.
const LOG_TICK_MAX_CANDIDATES: f64 = 4096.;

/// How the price axis formats labels for one scale state.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PriceAxisFormat {
    /// Fraction digits shared by every label on the axis.
    pub decimals: usize,
    /// Smallest price increment, `minmov / pricescale`.
    pub min_tick: f64,
    /// `true` when ticks sit on the min-tick grid and labels round to it.
    pub aligned: bool,
}

/// A price-axis tick with its label in the axis' shared precision.
#[derive(Debug, Clone, PartialEq)]
pub struct PriceTickMark {
    pub price: f64,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq)]
struct PriceGrid {
    ticks: Vec<f64>,
    decimals: usize,
    min_tick: f64,
    aligned: bool,
    // Cache key: the scale state the grid was built for.
    price_min: f64,
    price_max: f64,
    plot_h: f64,
    pct_base: f64,
    mode: u8,
    pricescale: f64,
    minmov: f64,
}

const MODE_LINEAR: u8 = 0;
const MODE_LOG: u8 = 1;
const MODE_PERCENT: u8 = 2;

thread_local! {
    /// The last grid built: the TypeScript keeps one per scale object; a
    /// frame asks the same scale state many times (ticks, then every label).
    static GRID: RefCell<Option<PriceGrid>> = const { RefCell::new(None) };
}

fn scale_mode(s: &PlotScale) -> u8 {
    if s.percent_scale {
        MODE_PERCENT
    } else if is_log_scale(s) {
        MODE_LOG
    } else {
        MODE_LINEAR
    }
}

/// Symbol tick size for a scale: the caller's pricescale, minmov from the symbol when it matches.
fn symbol_tick(s: &PlotScale, pricescale: Option<f64>) -> (f64, f64) {
    let info = s.price_format.as_ref();
    let mut ps = pricescale.or(info.and_then(|i| i.pricescale)).unwrap_or(100.);
    if !(ps > 0.) || !ps.is_finite() {
        ps = 1.;
    }
    let mm = match info {
        Some(i) if i.pricescale == Some(ps) => i.minmov.unwrap_or(1.),
        _ => 1.,
    };
    (ps, if mm > 0. && mm.is_finite() { mm } else { 1. })
}

fn price_grid(s: &PlotScale, pricescale: Option<f64>) -> PriceGrid {
    let (ps, mm) = symbol_tick(s, pricescale);
    let mode = scale_mode(s);
    GRID.with(|cell| {
        if let Some(hit) = cell.borrow().as_ref() {
            if hit.price_min == s.price_min
                && hit.price_max == s.price_max
                && hit.plot_h == s.plot_h
                && hit.pct_base == s.pct_base
                && hit.mode == mode
                && hit.pricescale == ps
                && hit.minmov == mm
            {
                return hit.clone();
            }
        }
        let grid = build_price_grid(s, mode, ps, mm);
        *cell.borrow_mut() = Some(grid.clone());
        grid
    })
}

/// `mantissa × 10^exponent` as the double nearest the decimal value.
fn scaled_int(mantissa: f64, exponent: i32) -> f64 {
    if exponent >= 0 {
        mantissa * 10f64.powi(exponent)
    } else {
        mantissa / 10f64.powi(-exponent)
    }
}

/// Fraction digits needed to print `x` exactly, or `None` beyond `MAX_PRICE_DECIMALS`.
fn decimals_needed(x: f64) -> Option<usize> {
    if !x.is_finite() {
        return None;
    }
    let a = x.abs();
    for d in 0..=MAX_PRICE_DECIMALS {
        let scaled = a * 10f64.powi(d as i32);
        if (scaled - js_round(scaled)).abs() <= 1e-9 * scaled.max(1.) {
            return Some(d);
        }
    }
    None
}

/// JavaScript's `Math.round`: halves go up.
fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

/// `Math.ceil` that treats a quotient within float noise of an integer as that integer.
fn ceil_units(q: f64) -> f64 {
    let whole = js_round(q);
    if (q - whole).abs() <= 1e-9 * q.abs().max(1.) {
        whole
    } else {
        q.ceil()
    }
}

/// `true` when `step` is a whole multiple of `min_tick`.
fn is_multiple_of(step: f64, min_tick: f64) -> bool {
    let units = step / min_tick;
    let whole = js_round(units);
    whole >= 1. && (units - whole).abs() <= 1e-9 * units.max(1.)
}

/// Largest 1/2/5 × 10ⁿ step not above `raw`.
fn nice_step(raw: f64) -> (f64, i32) {
    let exponent = raw.max(1e-300).log10().floor() as i32;
    let norm = raw / 10f64.powi(exponent);
    let mantissa = if norm >= 5. {
        5.
    } else if norm >= 2. {
        2.
    } else {
        1.
    };
    (mantissa, exponent)
}

fn build_price_grid(s: &PlotScale, mode: u8, pricescale: f64, minmov: f64) -> PriceGrid {
    let base = decimals_from_pricescale(pricescale);
    let min_tick = minmov / pricescale;
    let grid = |ticks: Vec<f64>, decimals: usize, aligned: bool| PriceGrid {
        ticks,
        decimals,
        min_tick,
        aligned,
        price_min: s.price_min,
        price_max: s.price_max,
        plot_h: s.plot_h,
        pct_base: s.pct_base,
        mode,
        pricescale,
        minmov,
    };
    let (lo, hi) = (s.price_min, s.price_max);
    if !(hi > lo) || !lo.is_finite() || !hi.is_finite() || !(s.plot_h > 0.) {
        return grid(Vec::new(), base, true);
    }

    if mode == MODE_PERCENT {
        // Percent ticks are round percentages; labels are formatted as "+x.xx%".
        let target = (s.plot_h / LINEAR_TICK_SPACING).floor().max(2.);
        let (mantissa, exponent) = nice_step((hi - lo) / target);
        let step = scaled_int(mantissa, exponent);
        let mut ticks = Vec::new();
        let mut k = (lo / step).ceil();
        while k * step <= hi {
            ticks.push(from_display(s, scaled_int(k * mantissa, exponent)));
            k += 1.;
        }
        return grid(ticks, base, false);
    }

    if mode == MODE_LOG {
        let mut ticks = log_ticks(lo, hi, s.plot_h, Some(min_tick));
        let mut aligned = true;
        if ticks.len() < 2 {
            ticks = log_ticks(lo, hi, s.plot_h, None);
            aligned = false;
        }
        let mut decimals = base;
        for t in &ticks {
            decimals = decimals.max(decimals_needed(*t).unwrap_or(base));
        }
        return grid(ticks, decimals, aligned);
    }

    let target = (s.plot_h / LINEAR_TICK_SPACING).floor().max(2.);
    let (nice_m, nice_e) = nice_step((hi - lo) / target);
    let nice_value = scaled_int(nice_m, nice_e);

    // Aligned: the 1/2/5 step rounded up to a whole number of min ticks.
    let units = ceil_units(nice_value / min_tick).max(1.);
    let step = (units * minmov) / pricescale;
    let k_from = (lo / step).ceil();
    let k_to = (hi / step).floor();
    if k_to - k_from + 1. >= 2. {
        let stride = units * minmov;
        let mut ticks = Vec::new();
        let mut k = k_from;
        while k <= k_to {
            ticks.push((k * stride) / pricescale);
            k += 1.;
        }
        let decimals = base
            .max(decimals_needed(step).unwrap_or(base))
            .max(decimals_needed(min_tick).unwrap_or(base));
        return grid(ticks, decimals.min(MAX_PRICE_DECIMALS), true);
    }

    // Fewer than two tradable prices fit: plain 1/2/5 steps, precision raised to match.
    let mut ticks = Vec::new();
    let mut k = (lo / nice_value).ceil();
    while k * nice_value <= hi {
        ticks.push(scaled_int(k * nice_m, nice_e));
        k += 1.;
    }
    let decimals = MAX_PRICE_DECIMALS.min(base.max((-nice_e).max(0) as usize));
    grid(ticks, decimals, false)
}

/// Decade-aware log ticks between display values `lo`..`hi` (log10 of price),
/// ascending, at least LOG_TICK_MIN_SPACING px apart.
///
/// 1. Powers of ten, or every k-th power when decades are closer than the
///    spacing (1e-6 / 1e-4 / 0.01 / 1 …).
/// 2. The 1-2-5 series inside each decade (1 / 2 / 5 / 10 / 20 / 50 …), when
///    both fit.
/// 3. Each gap between kept ticks (and the plot edges) is split by the finest
///    1, 2, 2.5 or 5 × 10ⁿ step that divides its end points and still fits,
///    repeated because the lower part of a log gap has more room. A narrow
///    range therefore reads 86,000 / 88,000 / 90,000 … and never 95,499.26.
///
/// With `min_tick`, only its multiples qualify.
fn log_ticks(lo: f64, hi: f64, plot_h: f64, min_tick: Option<f64>) -> Vec<f64> {
    let px_per_decade = plot_h / (hi - lo);
    let spacing = LOG_TICK_MIN_SPACING;
    let tradable = |value: f64| min_tick.is_none_or(|t| is_multiple_of(value, t));
    let px = |value: f64| (value.log10() - lo) * px_per_decade;
    let bottom = 10f64.powf(lo);
    let top = 10f64.powf(hi);
    let first_decade = lo.ceil();
    let last_decade = hi.floor();

    if px_per_decade < spacing {
        // Decades are closer than the minimum spacing: every k-th power of ten.
        let need = spacing / px_per_decade;
        let mag = 10f64.powf(need.log10().floor());
        let norm = need / mag;
        let stride = (if norm <= 1. {
            1.
        } else if norm <= 2. {
            2.
        } else if norm <= 5. {
            5.
        } else {
            10.
        }) * mag;
        let mut out = Vec::new();
        let mut n = (first_decade / stride).ceil() * stride;
        while n <= last_decade {
            let value = scaled_int(1., n as i32);
            if value > 0. && value.is_finite() && tradable(value) {
                out.push(value);
            }
            n += stride;
        }
        return out;
    }

    let mut kept: Vec<f64> = Vec::new();
    let mut n = first_decade;
    while n <= last_decade {
        let value = scaled_int(1., n as i32);
        if tradable(value) {
            kept.push(value);
        }
        n += 1.;
    }

    // The 1-2-5 series, all or nothing per decade so a decade never reads 1 / 2 / 10.
    let mut n = lo.floor();
    while n <= last_decade {
        let extra: Vec<f64> = [scaled_int(2., n as i32), scaled_int(5., n as i32)]
            .into_iter()
            .filter(|v| *v >= bottom && *v <= top && tradable(*v))
            .collect();
        if !extra.is_empty() {
            let mut merged: Vec<f64> = kept.iter().copied().chain(extra).collect();
            merged.sort_by(|a, b| a.total_cmp(b));
            let fits = merged.windows(2).all(|w| px(w[1]) - px(w[0]) >= spacing);
            if fits {
                kept = merged;
            }
        }
        n += 1.;
    }

    // Split every gap with the finest regular step that fits, until stable.
    for _pass in 0..8 {
        let mut next: Vec<f64> = Vec::new();
        let mut changed = false;
        for i in 0..=kept.len() {
            let a = if i > 0 { Some(kept[i - 1]) } else { None };
            let b = kept.get(i).copied();
            let inner = split_log_gap(a, b, bottom, top, &px, spacing, &tradable);
            if !inner.is_empty() {
                changed = true;
            }
            next.extend(inner);
            if let Some(b) = b {
                next.push(b);
            }
        }
        kept = next;
        if !changed {
            break;
        }
    }
    kept
}

/// Step mantissas tried per power of ten, coarse to fine: 5, 2.5, 2, 1 (as integer × 10^shift).
const LOG_SPLIT_STEPS: [(f64, i32); 4] = [(5., 0), (25., -1), (2., 0), (1., 0)];

/// Regular ticks strictly between kept ticks `a` and `b` (either may be a plot
/// edge, `None`): multiples of the finest 1/2/2.5/5 × 10ⁿ step that divides
/// both end points and keeps the tightest pair (the highest one, on a log
/// scale) at least `spacing` px apart. Empty when no step fits.
fn split_log_gap(
    a: Option<f64>,
    b: Option<f64>,
    bottom: f64,
    top: f64,
    px: &dyn Fn(f64) -> f64,
    spacing: f64,
    tradable: &dyn Fn(f64) -> bool,
) -> Vec<f64> {
    let low = a.unwrap_or(bottom);
    let high = b.unwrap_or(top);
    let width = high - low;
    if !(width > 0.) {
        return Vec::new();
    }
    struct Pick {
        mantissa: f64,
        exponent: i32,
        k_from: f64,
        k_to: f64,
    }
    let materialize = |pick: Option<Pick>| -> Vec<f64> {
        let Some(p) = pick else { return Vec::new() };
        let mut out = Vec::new();
        let mut k = p.k_from;
        while k <= p.k_to {
            let value = scaled_int(k * p.mantissa, p.exponent);
            if value >= bottom && value <= top {
                out.push(value);
            }
            k += 1.;
        }
        out
    };
    let mut best: Option<Pick> = None;
    let e0 = width.log10().floor() as i32;
    let mut e = e0;
    while e >= e0 - 18 {
        for (m, shift) in LOG_SPLIT_STEPS {
            let exponent = e + shift;
            let step = scaled_int(m, exponent);
            if !(step < width) {
                continue;
            }
            if a.is_some_and(|a| !is_multiple_of(a, step)) || b.is_some_and(|b| !is_multiple_of(b, step)) {
                continue;
            }
            if !tradable(step) {
                continue;
            }
            let k_from = match a {
                Some(a) => js_round(a / step) + 1.,
                None => (low / step - 1e-9).ceil(),
            };
            let k_to = match b {
                Some(b) => js_round(b / step) - 1.,
                None => (high / step + 1e-9).floor(),
            };
            if k_to < k_from {
                continue;
            }
            if k_to - k_from > LOG_TICK_MAX_CANDIDATES {
                return materialize(best);
            }
            // Equal price steps shrink in pixels as prices rise: the highest pair is the tightest.
            let highest = scaled_int(k_to * m, exponent);
            let tightest = if let Some(b) = b {
                px(b) - px(highest)
            } else if k_to > k_from {
                px(highest) - px(scaled_int((k_to - 1.) * m, exponent))
            } else if let Some(a) = a {
                px(highest) - px(a)
            } else {
                f64::INFINITY
            };
            if tightest < spacing {
                return materialize(best);
            }
            best = Some(Pick { mantissa: m, exponent, k_from, k_to });
        }
        e -= 1;
    }
    materialize(best)
}

/// Round a price to the axis' min tick (when the axis is on the tick grid) in
/// integer tick units, so 4,500.10 on a 0.25 grid reads 4,500.00.
fn round_to_min_tick(price: f64, grid: &PriceGrid) -> f64 {
    if !grid.aligned {
        return price;
    }
    let units = js_round((price * grid.pricescale) / grid.minmov);
    let rounded = (units * grid.minmov) / grid.pricescale;
    if rounded == 0. {
        0.
    } else {
        rounded
    }
}

/// Label precision and min-tick alignment of the price axis for `s`. Pass the
/// same `pricescale` the axis labels use (default: the symbol's, else 100).
pub fn price_axis_format(s: &PlotScale, pricescale: Option<f64>) -> PriceAxisFormat {
    let grid = price_grid(s, pricescale);
    PriceAxisFormat { decimals: grid.decimals, min_tick: grid.min_tick, aligned: grid.aligned }
}

/// Format a price for the price axis (tick labels, crosshair, last-price and
/// order tags). The built-in formatter prints every label of one axis with
/// the same fixed precision, rounded to the symbol's min tick, in the chart's
/// locale. Percent scale prints "+x.xx%".
pub fn format_axis_price(s: &PlotScale, price: f64, pricescale: f64) -> String {
    if s.percent_scale {
        let mut pct = to_display(s, price);
        if pct.abs() < 0.005 {
            pct = 0.;
        }
        let sign = if pct >= 0. { "+" } else { "" };
        return format!("{sign}{pct:.2}%");
    }
    let locale = match &s.price_format {
        Some(f) => match f.format_price.builtin_locale() {
            Some(_) => f.locale.clone(),
            // A custom formatter receives the raw price and owns its digits.
            None => return f.format_price.format(price, pricescale),
        },
        None => crate::util::format::DEFAULT_LOCALE.to_string(),
    };
    if !price.is_finite() {
        return String::new();
    }
    let grid = price_grid(s, Some(pricescale));
    let price = round_to_min_tick(price, &grid);
    if s.price_format.as_ref().is_some_and(|f| f.format_price.compact()) {
        if let Some(label) = format_compact_price(price, compact_tick_step(&grid.ticks)) {
            return label;
        }
        if price == 0. {
            return "0".to_string();
        }
    }
    format_price_fixed(price, grid.decimals, &locale)
}

/// The smallest gap between neighbouring ticks from 1,000 up: the step the
/// compact labels must tell apart (0 when fewer than two such ticks).
fn compact_tick_step(ticks: &[f64]) -> f64 {
    ticks
        .windows(2)
        .filter(|w| w[0].abs() >= 1e3 && w[1].abs() >= 1e3)
        .map(|w| (w[1] - w[0]).abs())
        .fold(0., |min: f64, gap| if min == 0. { gap } else { min.min(gap) })
}

/// Tick prices for the price axis, ascending. See [`compute_price_tick_marks`] for labels.
pub fn compute_price_ticks(s: &PlotScale) -> Vec<f64> {
    price_grid(s, None).ticks
}

/// Tick prices with their labels, all in the axis' shared precision.
pub fn compute_price_tick_marks(s: &PlotScale) -> Vec<PriceTickMark> {
    let (pricescale, _) = symbol_tick(s, None);
    price_grid(s, None)
        .ticks
        .into_iter()
        .map(|price| PriceTickMark { price, label: format_axis_price(s, price, pricescale) })
        .collect()
}

/// A time-axis tick: the bar index and its time (ms).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TimeTick {
    pub index: usize,
    pub time: f64,
}

pub fn compute_time_ticks(bars: &[Bar], s: &PlotScale) -> Vec<TimeTick> {
    if bars.is_empty() {
        return Vec::new();
    }
    let IndexRange { from, to } = s.visible_range;
    let start = from.floor().max(0.);
    let end = to.ceil().min((bars.len() - 1) as f64);
    if end < start {
        return Vec::new();
    }
    let (start, end) = (start as usize, end as usize);
    let target = (s.plot_w / 110.).floor().max(2.);
    let span_ms = (bars[end].time - bars[start].time).max(1.);
    let step = NICE_TIME_STEPS
        .iter()
        .copied()
        .find(|t| span_ms / t <= target)
        .unwrap_or(NICE_TIME_STEPS[NICE_TIME_STEPS.len() - 1]);

    let mut ticks = Vec::new();
    let mut last_bucket: Option<f64> = None;
    for (i, bar) in bars.iter().enumerate().take(end + 1).skip(start) {
        let bucket = (bar.time / step).floor();
        if last_bucket != Some(bucket) {
            ticks.push(TimeTick { index: i, time: bar.time });
            last_bucket = Some(bucket);
        }
    }
    ticks
}

fn utc(ms: f64) -> chrono::DateTime<Utc> {
    Utc.timestamp_millis_opt(ms as i64).single().unwrap_or_default()
}

fn intraday(kind: &str) -> bool {
    matches!(kind, "seconds" | "minutes" | "hours")
}

pub fn format_axis_time(ms: f64, kind: &str) -> String {
    let d = utc(ms);
    let month = MONTHS[d.month0() as usize];
    if intraday(kind) {
        if d.hour() == 0 && d.minute() == 0 && d.second() == 0 {
            return format!("{} {month}", d.day());
        }
        if kind == "seconds" {
            return format!("{:02}:{:02}:{:02}", d.hour(), d.minute(), d.second());
        }
        return format!("{:02}:{:02}", d.hour(), d.minute());
    }
    format!("{} {month}", d.day())
}

pub fn format_crosshair_time(ms: f64, kind: &str) -> String {
    let d = utc(ms);
    let year = d.year().to_string();
    let short_year = &year[year.len().saturating_sub(2)..];
    let date = format!("{} {} '{short_year}", d.day(), MONTHS[d.month0() as usize]);
    if !intraday(kind) {
        return date;
    }
    let hm = format!("{:02}:{:02}", d.hour(), d.minute());
    if kind == "seconds" {
        format!("{date} {hm}:{:02}", d.second())
    } else {
        format!("{date} {hm}")
    }
}

/// The kind of a resolution (`seconds`, `minutes`, `hours`, …); `minutes`
/// for one that does not parse (the TypeScript throws).
pub fn resolution_kind(res: &str) -> &'static str {
    match parse_resolution(res) {
        Ok(p) => p.kind.as_str(),
        Err(_) => "minutes",
    }
}

/// Result of [`auto_fit_price_range`]: display-space bounds for the scale.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PriceFit {
    pub price_min: f64,
    pub price_max: f64,
    pub pct_base: f64,
    /// Log scale was requested but cannot represent the visible data (a value
    /// at or below zero) or the manual range; the bounds are linear. Store it
    /// on the scale as [`PlotScale::log_fallback`].
    pub log_fallback: bool,
}

static WARNED_LOG_FALLBACK: AtomicBool = AtomicBool::new(false);

/// Whether the log scale fell back to linear at least once (the TypeScript
/// warns on the console once; the host may say it).
pub fn log_fallback_warned() -> bool {
    WARNED_LOG_FALLBACK.load(Ordering::Relaxed)
}

/// First finite, non-zero close in the visible range: the 0 % line of percent mode.
fn percent_base(bars: &[Bar], start: usize, end: usize) -> f64 {
    for b in bars.iter().take(end.saturating_add(1)).skip(start) {
        if b.close != 0. && b.close.is_finite() {
            return b.close;
        }
    }
    match bars.get(start).or(bars.first()) {
        Some(f) if f.close != 0. && f.close.is_finite() => f.close,
        _ => 1.,
    }
}

/// Fit the price scale to the visible bars (or apply the manual range).
///
/// Any finite price counts, including zero and negative values (spreads,
/// WTI at -37, funding rates, P&L); a bar whose close is not a finite number
/// is whitespace and ignored. A missing open, high or low falls back to the
/// close. Log scale uses positive data only: when the visible data or the
/// manual range reaches zero or below, the fit is linear and `log_fallback`
/// is set.
pub fn auto_fit_price_range(
    bars: &[Bar],
    s: &PlotScale,
    auto_scale: bool,
    manual: Option<crate::core::context::PriceRange>,
) -> PriceFit {
    let IndexRange { from, to } = s.visible_range;
    let start = from.floor().max(0.);
    let end = to.ceil().min(bars.len() as f64 - 1.);
    let (start_i, end_i) = (start as usize, if end < 0. { 0 } else { end as usize });
    let pct_base = percent_base(bars, start_i, if end < start { start_i.saturating_sub(1) } else { end_i });

    let mut body_hi = f64::NEG_INFINITY;
    let mut body_lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    let mut lo = f64::INFINITY;
    if end >= start {
        for b in bars.iter().take(end_i + 1).skip(start_i) {
            let c = b.close;
            if !c.is_finite() {
                continue;
            }
            let o = if b.open.is_finite() { b.open } else { c };
            let b_h = o.max(c);
            let b_l = o.min(c);
            body_hi = body_hi.max(b_h);
            body_lo = body_lo.min(b_l);
            let high = if b.high.is_finite() { b.high.max(b_h) } else { b_h };
            let low = if b.low.is_finite() { b.low.min(b_l) } else { b_l };
            hi = hi.max(high);
            lo = lo.min(low);
        }
    }
    let has_data = body_hi.is_finite() && body_lo.is_finite();

    let use_manual = manual.is_some() && !auto_scale;
    let want_log = s.log_scale && !s.percent_scale;
    let log_fallback =
        want_log && ((has_data && lo <= 0.) || (use_manual && !(manual.is_some_and(|m| m.min > 0.))));
    if log_fallback {
        WARNED_LOG_FALLBACK.store(true, Ordering::Relaxed);
    }
    let scale = PlotScale { pct_base, log_fallback, ..s.clone() };

    if let (true, Some(m)) = (use_manual, manual) {
        let price_min = to_display(&scale, m.min);
        let mut price_max = to_display(&scale, m.max);
        if price_min >= price_max {
            price_max = price_min + 1.;
        }
        return PriceFit { price_min, price_max, pct_base, log_fallback };
    }

    if !has_data {
        return PriceFit { price_min: 0., price_max: 1., pct_base, log_fallback };
    }
    // Clamp extreme wicks to one body range (or 6 % of the price level) beyond
    // the bodies so a single bad print does not flatten every candle.
    let body_range = body_hi - body_lo;
    let level = body_hi.abs().max(body_lo.abs());
    let wick_room = body_range.max(level * 0.06);
    hi = hi.min(body_hi + wick_room);
    lo = lo.max(body_lo - wick_room);
    if lo >= hi {
        // Flat data: centre it in a band of ±1 % of its level (±1 around zero).
        if body_lo > 0. {
            lo = body_lo * 0.99;
            hi = body_hi * 1.01;
        } else {
            let half = if level > 0. { level * 0.01 } else { 1. };
            lo = body_lo - half;
            hi = body_hi + half;
        }
    }
    if is_log_scale(&scale) {
        lo = lo.max(hi * 1e-6).max(f64::MIN_POSITIVE);
    }
    let d_hi = to_display(&scale, hi);
    let d_lo = to_display(&scale, lo);
    let pad = (d_hi - d_lo) * 0.08;
    let mut price_min = d_lo - pad;
    let mut price_max = d_hi + pad;
    if !(price_min < price_max) {
        let mid = if d_lo.is_finite() { d_lo } else { 0. };
        price_min = mid - 0.5;
        price_max = mid + 0.5;
    }
    PriceFit { price_min, price_max, pct_base, log_fallback }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scale(lo: f64, hi: f64, h: f64) -> PlotScale {
        PlotScale {
            plot_w: 600.,
            plot_h: h,
            price_min: lo,
            price_max: hi,
            pct_base: 1.,
            visible_range: IndexRange { from: 0., to: 100. },
            ..PlotScale::default()
        }
    }

    #[test]
    fn x_and_index_are_inverse() {
        let s = scale(0., 1., 400.);
        for i in [0., 3.5, 99.] {
            assert!((index_for_x(&s, x_for_index(&s, i)) - i).abs() < 1e-9);
        }
        assert!((price_for_y(&s, y_for_price(&s, 0.25)) - 0.25).abs() < 1e-12);
    }

    #[test]
    fn linear_ticks_sit_on_the_min_tick_grid() {
        let s = scale(100., 112., 560.);
        let ticks = compute_price_ticks(&s);
        assert!(ticks.len() >= 2);
        for t in &ticks {
            assert!(is_multiple_of(*t, 0.01));
        }
        // 1/2/5 steps: 10 ticks targeted over a 12-wide range → a step of 1 or 2.
        let step = ticks[1] - ticks[0];
        assert!((step - 1.).abs() < 1e-9 || (step - 2.).abs() < 1e-9, "{step}");
    }

    #[test]
    fn a_zoomed_axis_raises_its_precision_past_the_min_tick() {
        let s = scale(0.0000170, 0.0000190, 400.);
        let f = price_axis_format(&s, None);
        assert!(!f.aligned && f.decimals >= 7, "{f:?}");
    }

    #[test]
    fn log_ticks_are_round_and_spaced() {
        let s = PlotScale { log_scale: true, ..scale(4.0, 5.0, 400.) };
        let ticks = compute_price_ticks(&s);
        assert!(ticks.len() >= 2);
        let px = |v: f64| (v.log10() - 4.) * 400.;
        for w in ticks.windows(2) {
            assert!(px(w[1]) - px(w[0]) >= LOG_TICK_MIN_SPACING - 1e-6, "{ticks:?}");
        }
        assert!(ticks.contains(&10_000.) && ticks.contains(&100_000.));
    }

    #[test]
    fn autofit_pads_the_bodies_and_clamps_wicks() {
        let bars: Vec<Bar> = (0..10)
            .map(|i| Bar {
                time: i as f64 * 60_000.,
                open: 100.,
                close: 101.,
                high: if i == 5 { 1_000. } else { 102. },
                low: 99.,
                volume: None,
            })
            .collect();
        let s = PlotScale { visible_range: IndexRange { from: 0., to: 9. }, ..scale(0., 1., 400.) };
        let fit = auto_fit_price_range(&bars, &s, true, None);
        assert!(fit.price_max < 120., "the bad print is clamped: {fit:?}");
        assert!(fit.price_min < 99. && fit.price_max > 102.);
        assert_eq!(fit.pct_base, 101.);
    }

    #[test]
    fn log_on_non_positive_data_falls_back_to_linear() {
        let bars = vec![Bar { time: 0., open: -1., close: 1., high: 1., low: -1., volume: None }];
        let s = PlotScale { log_scale: true, visible_range: IndexRange { from: 0., to: 0. }, ..scale(0., 1., 400.) };
        assert!(auto_fit_price_range(&bars, &s, true, None).log_fallback);
    }

    #[test]
    fn axis_times_read_in_utc() {
        // 2024-03-05 14:07:09 UTC
        let ms = 1_709_647_629_000.;
        assert_eq!(format_axis_time(ms, "minutes"), "14:07");
        assert_eq!(format_axis_time(ms, "seconds"), "14:07:09");
        assert_eq!(format_axis_time(ms, "days"), "5 Mar");
        assert_eq!(format_crosshair_time(ms, "minutes"), "5 Mar '24 14:07");
    }

    #[test]
    fn percent_labels_carry_their_sign() {
        let s = PlotScale { percent_scale: true, pct_base: 100., ..scale(-10., 10., 400.) };
        assert_eq!(format_axis_price(&s, 105., 100.), "+5.00%");
        assert_eq!(format_axis_price(&s, 100.001, 100.), "+0.00%");
    }
}
