//! Port of raze-charts `src/studies/calc.ts`.
//!
//! Pure study calculators over OHLC bars. Values align 1:1 with `bars`
//! indices; leading warm-up samples are `None`.
//!
//! Missing data: a non-finite sample (NaN, ±Infinity, or a bar field that is
//! not a number) is a gap. It emits `None` and is left out of every window
//! and recurrence, exactly as if that bar did not exist, so one bad bar from a
//! feed never poisons the rest of the history. Zero and negative prices are
//! ordinary values (spreads, basis, P&L series, WTI in April 2020).

use crate::studies::types::StudySource;
use crate::util::time::zone::{civil_from_days, get_time_zone, TimeZone, DAY_MS};
use crate::types::Bar;

type Series = Vec<Option<f64>>;

fn nulls(length: usize) -> Series {
    vec![None; length]
}

/// Window length as a positive integer, or 0 when the length is unusable.
fn period(length: f64) -> usize {
    let value = length.floor();
    if value.is_finite() && value >= 1. {
        value as usize
    } else {
        0
    }
}

/// Run `kernel` over the finite samples only and scatter each series it
/// returns back onto the original indices; gap indices stay `None`. Series
/// without gaps (the common case) go straight to the kernel with no copies.
fn over_finite(values: &[f64], kernel: impl FnOnce(&[f64]) -> Vec<Series>) -> Vec<Series> {
    let n = values.len();
    let gaps = values.iter().filter(|value| !value.is_finite()).count();
    if gaps == 0 {
        return kernel(values);
    }
    let mut finite = Vec::with_capacity(n - gaps);
    let mut index = Vec::with_capacity(n - gaps);
    for (i, &value) in values.iter().enumerate() {
        if !value.is_finite() {
            continue;
        }
        finite.push(value);
        index.push(i);
    }
    kernel(&finite)
        .into_iter()
        .map(|inner| {
            let mut out = nulls(n);
            for (j, value) in inner.into_iter().enumerate() {
                out[index[j]] = value;
            }
            out
        })
        .collect()
}

// ── Sources ─────────────────────────────────────────────────────────────────

/// One bar's value for a price source. Non-numeric fields read as NaN (a
/// gap). `volume` treats a missing field as a gap too, so a feed without
/// volume does not plot a flat zero line.
pub fn source_value(bar: &Bar, source: StudySource) -> f64 {
    let high = bar.high;
    let low = bar.low;
    let close = bar.close;
    match source {
        StudySource::Open => bar.open,
        StudySource::High => high,
        StudySource::Low => low,
        StudySource::Hl2 => (high + low) / 2.,
        StudySource::Hlc3 => (high + low + close) / 3.,
        StudySource::Ohlc4 => (bar.open + high + low + close) / 4.,
        StudySource::Hlcc4 => (high + low + 2. * close) / 4.,
        StudySource::Volume => bar.volume.unwrap_or(f64::NAN),
        StudySource::Close => close,
    }
}

/// Source values for every bar (`close` by default). Gaps are NaN.
pub fn source_values(bars: &[Bar], source: StudySource) -> Vec<f64> {
    bars.iter().map(|bar| source_value(bar, source)).collect()
}

/// Closing prices, unchanged: zero and negative closes are real values and a
/// non-numeric close is NaN (a gap every kernel skips).
pub fn closes_from_bars(bars: &[Bar]) -> Vec<f64> {
    source_values(bars, StudySource::Close)
}

/// Shift a series by `offset` bars, TradingView-style: a positive offset
/// moves the plot right (later bars), a negative one left. Samples shifted
/// past either end are dropped; the vacated end is `None`.
pub fn offset_series(values: Vec<Option<f64>>, offset: f64) -> Vec<Option<f64>> {
    let shift = offset.trunc();
    if shift == 0. || !shift.is_finite() {
        return values;
    }
    let n = values.len() as f64;
    let mut out = nulls(values.len());
    let mut i = (-shift).max(0.);
    while i < n && i + shift < n {
        out[(i + shift) as usize] = values[i as usize];
        i += 1.;
    }
    out
}

// ── Rolling window ──────────────────────────────────────────────────────────

/// What the rolling window reports besides the mean.
#[derive(Clone, Copy)]
enum Spread {
    None,
    Dev,
    /// mean ± multiplier·dev.
    Bands(f64),
}

struct Moments {
    mean: Series,
    /// Present for `Spread::Dev`.
    dev: Option<Series>,
    /// mean ± multiplier·dev, present when `spread` is a multiplier.
    upper: Option<Series>,
    lower: Option<Series>,
}

/// M2 below this fraction of the rounding budget means the sliding update
/// has cancelled (a spike or an old price level just left the window):
/// recompute. Rounding since the last exact pass is a few ulps of the budget,
/// so M2 stays within ~1e-10 relative of the two-pass value. Ordinary series
/// keep budget/M2 below ~1e3 between resyncs, so this only fires on real
/// cancellation.
const CANCELLATION: f64 = 1e-5;

/// Rounding error of `total + value` (Neumaier), to carry alongside the sum.
fn roundoff(total: f64, value: f64) -> f64 {
    let next = total + value;
    if total.abs() >= value.abs() {
        total - next + value
    } else {
        value - next + total
    }
}

/// Rolling mean and population standard deviation of every full window, in
/// one O(n) pass over gap-free samples.
///
/// The mean slides a Neumaier-compensated window sum, adding the new sample
/// and subtracting the old one separately so a spike entering and leaving
/// cancels exactly; SMA and the Bollinger basis share it bit for bit.
///
/// The spread slides the sum of squared deviations by the exact identity
/// M2' = M2 + (x - y)(x - mean' + y - mean) on samples taken relative to a
/// shift (the window's first sample at the last exact pass), so a level far
/// from zero (BTC at 60 000 with cent ticks) does not cancel, while `budget`
/// bounds the rounding those updates made. The window is recomputed exactly
/// (corrected two-pass) when M2 cancels against that budget, which recovers
/// the bands the moment a bad print or an old price level leaves the window,
/// and every max(256, 8·len) windows regardless, at an amortised cost of at
/// most 1/4 of a pass. A flat window reads exactly 0.
fn rolling_moments(xs: &[f64], len: usize, spread: Spread) -> Moments {
    let n = xs.len();
    let mut mean = nulls(n);
    let with_dev = !matches!(spread, Spread::None);
    let k = match spread {
        Spread::Bands(multiplier) => multiplier,
        _ => 0.,
    };
    let mut dev = matches!(spread, Spread::Dev).then(|| nulls(n));
    let mut upper = matches!(spread, Spread::Bands(_)).then(|| nulls(n));
    let mut lower = matches!(spread, Spread::Bands(_)).then(|| nulls(n));
    let lenf = len as f64;
    let mut total = 0.; // Σx over the window…
    let mut carry = 0.; // …and its Neumaier compensation
    let resync = (len * 8).max(256);
    let mut shift = 0.;
    let mut sum = 0.; // Σ(x - shift) over the window…
    let mut sum_carry = 0.; // …and its compensation
    let mut m = 0.; // window mean - shift
    let mut m2: f64 = 0.;
    let mut budget = 0.;
    let mut since_exact = resync;
    for &x in xs.iter().take(len - 1) {
        carry += roundoff(total, x);
        total += x;
    }
    // Branch-free window: add the entering sample before the outputs and
    // subtract the leaving one after them (keeps this loop as fast as a plain
    // sum).
    for i in (len - 1)..n {
        let x = xs[i];
        carry += roundoff(total, x);
        total += x;
        let basis = (total + carry) / lenf;
        mean[i] = Some(basis);
        let leaving = xs[i + 1 - len];
        carry += roundoff(total, -leaving);
        total -= leaving;
        if !with_dev {
            continue;
        }
        if since_exact < resync {
            let xv = x - shift;
            let yv = xs[i - len] - shift;
            let step = xv - yv;
            let previous = m;
            sum_carry += roundoff(sum, step);
            sum += step;
            m = (sum + sum_carry) / lenf;
            m2 += step * (xv - m + yv - previous);
            let size = xv.abs() + yv.abs();
            budget += size * (size + m.abs() + previous.abs());
            since_exact += 1;
        }
        if since_exact >= resync || m2 < budget * CANCELLATION {
            let first = i + 1 - len;
            shift = xs[first];
            sum = 0.;
            sum_carry = 0.;
            for &value in &xs[first + 1..=i] {
                sum += value - shift;
            }
            m = sum / lenf;
            let mut squares = 0.;
            let mut residual = 0.;
            for &value in &xs[first..=i] {
                let d = value - shift - m;
                squares += d * d;
                residual += d;
            }
            m2 = (squares - (residual * residual) / lenf).max(0.);
            budget = 0.;
            since_exact = 0;
        }
        let d = (m2 / lenf).sqrt();
        if let Some(dev) = dev.as_mut() {
            dev[i] = Some(d);
        }
        if let (Some(upper), Some(lower)) = (upper.as_mut(), lower.as_mut()) {
            upper[i] = Some(basis + k * d);
            lower[i] = Some(basis - k * d);
        }
    }
    Moments { mean, dev, upper, lower }
}

// ── Moving averages ─────────────────────────────────────────────────────────

/// Simple moving average: O(n) for any window; the compensated window sum
/// never drifts, even past a bad print.
pub fn sma(closes: &[f64], length: f64) -> Vec<Option<f64>> {
    let len = period(length);
    if len == 0 {
        return nulls(closes.len());
    }
    over_finite(closes, |xs| vec![rolling_moments(xs, len, Spread::None).mean]).swap_remove(0)
}

/// TradingView-style EMA: seeded with the SMA of the first `length` samples.
pub fn ema(closes: &[f64], length: f64) -> Vec<Option<f64>> {
    let len = period(length);
    if len == 0 {
        return nulls(closes.len());
    }
    over_finite(closes, |xs| {
        let mut out = nulls(xs.len());
        if xs.len() < len {
            return vec![out];
        }
        let mut sum = 0.;
        for &x in &xs[..len] {
            sum += x;
        }
        let mut prev = sum / len as f64;
        out[len - 1] = Some(prev);
        let k = 2. / (len as f64 + 1.);
        for i in len..xs.len() {
            prev = xs[i] * k + prev * (1. - k);
            out[i] = Some(prev);
        }
        vec![out]
    })
    .swap_remove(0)
}

// ── RSI ─────────────────────────────────────────────────────────────────────

/// RSI together with the Wilder averages behind it (for incremental updates).
#[derive(Debug, Clone, PartialEq)]
pub struct RsiState {
    pub rsi: Vec<Option<f64>>,
    pub avg_gain: Vec<Option<f64>>,
    pub avg_loss: Vec<Option<f64>>,
}

fn rsi_of(avg_gain: f64, avg_loss: f64) -> f64 {
    if avg_loss == 0. {
        100.
    } else {
        100. - 100. / (1. + avg_gain / avg_loss)
    }
}

/// Wilder RSI plus its smoothed gain/loss averages, aligned with `closes`.
/// Gaps are skipped: the change across a gap is measured from the last finite
/// close.
pub fn rsi_state(closes: &[f64], length: f64) -> RsiState {
    wilder_rsi(closes, length, true)
}

fn wilder_rsi(closes: &[f64], length: f64, with_state: bool) -> RsiState {
    let len = period(length);
    let n = closes.len();
    if len == 0 {
        return RsiState { rsi: nulls(n), avg_gain: nulls(n), avg_loss: nulls(n) };
    }
    let mut results = over_finite(closes, |xs| {
        let mut out = nulls(xs.len());
        let mut g = if with_state { nulls(xs.len()) } else { Vec::new() };
        let mut l = if with_state { nulls(xs.len()) } else { Vec::new() };
        if xs.len() < len + 1 {
            return if with_state { vec![out, g, l] } else { vec![out] };
        }
        let mut avg_gain = 0.;
        let mut avg_loss = 0.;
        for i in 1..=len {
            let d = xs[i] - xs[i - 1];
            if d >= 0. {
                avg_gain += d;
            } else {
                avg_loss -= d;
            }
        }
        let lenf = len as f64;
        avg_gain /= lenf;
        avg_loss /= lenf;
        if with_state {
            g[len] = Some(avg_gain);
            l[len] = Some(avg_loss);
        }
        out[len] = Some(rsi_of(avg_gain, avg_loss));
        for i in (len + 1)..xs.len() {
            let d = xs[i] - xs[i - 1];
            avg_gain = (avg_gain * (lenf - 1.) + if d > 0. { d } else { 0. }) / lenf;
            avg_loss = (avg_loss * (lenf - 1.) + if d < 0. { -d } else { 0. }) / lenf;
            if with_state {
                g[i] = Some(avg_gain);
                l[i] = Some(avg_loss);
            }
            out[i] = Some(rsi_of(avg_gain, avg_loss));
        }
        if with_state {
            vec![out, g, l]
        } else {
            vec![out]
        }
    })
    .into_iter();
    let rsi = results.next().unwrap_or_default();
    RsiState { rsi, avg_gain: results.next().unwrap_or_default(), avg_loss: results.next().unwrap_or_default() }
}

/// RSI (Wilder). Returns 0–100.
pub fn rsi(closes: &[f64], length: f64) -> Vec<Option<f64>> {
    wilder_rsi(closes, length, false).rsi
}

// ── Volatility ──────────────────────────────────────────────────────────────

/// Rolling population standard deviation (TradingView's `ta.stdev`), O(n)
/// for any window.
pub fn stdev(closes: &[f64], length: f64) -> Vec<Option<f64>> {
    let len = period(length);
    if len < 2 {
        return nulls(closes.len());
    }
    over_finite(closes, |xs| vec![rolling_moments(xs, len, Spread::Dev).dev.unwrap_or_default()]).swap_remove(0)
}

/// Bollinger Bands: the basis and the two bands.
#[derive(Debug, Clone, PartialEq)]
pub struct BollingerBands {
    pub mid: Vec<Option<f64>>,
    pub upper: Vec<Option<f64>>,
    pub lower: Vec<Option<f64>>,
}

/// Bollinger Bands: SMA basis ± `multiplier` population standard
/// deviations, one O(n) pass. The TypeScript's default multiplier is 2.
pub fn bollinger(closes: &[f64], length: f64, multiplier: f64) -> BollingerBands {
    let len = period(length);
    if len < 2 {
        // A one-bar window has no spread: the bands collapse onto the basis.
        let mid = sma(closes, length);
        return BollingerBands { upper: mid.clone(), lower: mid.clone(), mid };
    }
    let mut results = over_finite(closes, |xs| {
        let bands = rolling_moments(xs, len, Spread::Bands(multiplier));
        vec![bands.mean, bands.upper.unwrap_or_default(), bands.lower.unwrap_or_default()]
    })
    .into_iter();
    let mid = results.next().unwrap_or_default();
    let upper = results.next().unwrap_or_default();
    let lower = results.next().unwrap_or_default();
    BollingerBands { mid, upper, lower }
}

// ── MACD ────────────────────────────────────────────────────────────────────

/// The MACD line, its signal EMA and their difference.
#[derive(Debug, Clone, PartialEq)]
pub struct Macd {
    pub macd: Vec<Option<f64>>,
    pub signal: Vec<Option<f64>>,
    pub hist: Vec<Option<f64>>,
}

/// MACD. The TypeScript's defaults are fast 12, slow 26, signal 9.
pub fn macd(closes: &[f64], fast: f64, slow: f64, signal: f64) -> Macd {
    let fast_ema = ema(closes, fast);
    let slow_ema = ema(closes, slow);
    let macd_line: Series = fast_ema
        .iter()
        .zip(&slow_ema)
        .map(|(a, b)| match (a, b) {
            (Some(a), Some(b)) => Some(a - b),
            _ => None,
        })
        .collect();
    // The signal EMA runs over the defined MACD samples only (warm-up and
    // gaps are skipped), so it seeds `signal` samples after the MACD line
    // starts.
    let signal_input: Vec<f64> = macd_line.iter().map(|value| value.unwrap_or(f64::NAN)).collect();
    let signal_line = ema(&signal_input, signal);
    let hist: Series = macd_line
        .iter()
        .zip(&signal_line)
        .map(|(value, s)| match (value, s) {
            (Some(value), Some(s)) => Some(value - s),
            _ => None,
        })
        .collect();
    Macd { macd: macd_line, signal: signal_line, hist }
}

// ── VWAP ────────────────────────────────────────────────────────────────────

/// When a VWAP accumulation restarts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum VwapAnchor {
    #[default]
    Session,
    Week,
    Month,
    Quarter,
    Year,
}

impl VwapAnchor {
    pub fn as_str(self) -> &'static str {
        match self {
            VwapAnchor::Session => "session",
            VwapAnchor::Week => "week",
            VwapAnchor::Month => "month",
            VwapAnchor::Quarter => "quarter",
            VwapAnchor::Year => "year",
        }
    }

    pub fn parse(value: &str) -> Option<VwapAnchor> {
        [VwapAnchor::Session, VwapAnchor::Week, VwapAnchor::Month, VwapAnchor::Quarter, VwapAnchor::Year]
            .into_iter()
            .find(|anchor| anchor.as_str() == value)
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct VwapOptions {
    /// Reset period. Default `session`: every trading day at the session
    /// start.
    pub anchor: Option<VwapAnchor>,
    /// IANA zone the session is defined in (the symbol's `timezone`).
    /// Default UTC.
    pub timezone: Option<String>,
    /// TradingView session string (`0930-1600`, `1700-1600`,
    /// `0930-1200,1300-1600:23456`, `24x7`). The trading day starts at its
    /// first segment's start; a segment that ends at or before its start runs
    /// overnight into the next calendar day. Default `24x7` (midnight to
    /// midnight).
    pub session: Option<String>,
    /// Price averaged against volume. Default `hlc3`, the typical price.
    pub source: Option<StudySource>,
}

/// Start of the trading day in minutes after local midnight, and whether it
/// runs overnight.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SessionStart {
    pub minutes: f64,
    pub overnight: bool,
}

/// `/^(\d{2})(\d{2})-(\d{2})(\d{2})$/`: the four two-digit fields.
fn session_segment(text: &str) -> Option<[f64; 4]> {
    let bytes = text.as_bytes();
    if bytes.len() != 9 || bytes[4] != b'-' {
        return None;
    }
    let digits: Vec<u8> = bytes[..4].iter().chain(&bytes[5..]).copied().collect();
    if !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let field = |i: usize| f64::from((digits[i] - b'0') * 10 + (digits[i + 1] - b'0'));
    Some([field(0), field(2), field(4), field(6)])
}

/// Parse where a TradingView session string starts its trading day.
/// Returns None for an unparseable string.
pub fn parse_session_start(session: Option<&str>) -> Option<SessionStart> {
    let text = crate::studies::js::trim(session.unwrap_or(""));
    if text.is_empty() || text.eq_ignore_ascii_case("24x7") {
        return Some(SessionStart { minutes: 0., overnight: false });
    }
    let segment = text.split(['|', ',']).next().unwrap_or("");
    let first = crate::studies::js::trim(segment.split(':').next().unwrap_or(""));
    let [start_h, start_m, end_h, end_m] = session_segment(first)?;
    let start = start_h * 60. + start_m;
    let end = end_h * 60. + end_m;
    if start >= 24. * 60. || end > 24. * 60. {
        return None;
    }
    // "0000-0000" and "0000-2400" are whole days; "1700-1600" spans midnight.
    Some(SessionStart { minutes: start, overnight: start > 0. && end <= start })
}

/// Trading-day number (days since 1970-01-01, local calendar) of an instant,
/// for a session that starts `start.minutes` after local midnight. An
/// overnight session belongs to the day it ends on, as exchanges date it.
fn trading_day(zone: &TimeZone, time: f64, start: SessionStart) -> f64 {
    let wall = match zone.fixed_offset() {
        None => zone.to_wall(time),
        Some(offset) => time + offset,
    };
    let day = ((wall - start.minutes * 60_000.) / DAY_MS).floor();
    if start.overnight {
        day + 1.
    } else {
        day
    }
}

fn anchor_key(day: f64, anchor: VwapAnchor) -> f64 {
    match anchor {
        // 1970-01-01 was a Thursday; weeks start on Monday like TradingView's.
        VwapAnchor::Week => ((day + 3.) / 7.).floor(),
        VwapAnchor::Month | VwapAnchor::Quarter | VwapAnchor::Year => {
            let civil = civil_from_days(day);
            match anchor {
                VwapAnchor::Year => civil.year,
                VwapAnchor::Month => civil.year * 12. + civil.month,
                _ => civil.year * 4. + ((civil.month - 1.) / 3.).floor(),
            }
        }
        VwapAnchor::Session => day,
    }
}

/// Anchored volume-weighted average price. The accumulation resets at the
/// start of each anchor period, measured in the symbol's session and time
/// zone, so a session that crosses UTC midnight (ASX, CME Globex) stays
/// continuous. A bar with no volume carries the running VWAP; a bar whose
/// price or volume is not finite is a gap (`None`) and does not touch the
/// accumulation. An unknown zone or session string is the TypeScript's
/// RangeError.
pub fn vwap(bars: &[Bar], options: &VwapOptions) -> Result<Vec<Option<f64>>, String> {
    let mut out = nulls(bars.len());
    let anchor = options.anchor.unwrap_or_default();
    let zone = get_time_zone(options.timezone.as_deref().unwrap_or(""))?;
    let Some(start) = parse_session_start(options.session.as_deref()) else {
        return Err(format!(
            "[raze-charts] unrecognised session \"{}\"; use TradingView's HHMM-HHMM form, for example \"0930-1600\" or \"24x7\"",
            options.session.as_deref().unwrap_or("undefined")
        ));
    };
    let source = options.source.unwrap_or(StudySource::Hlc3);
    let mut pv = 0.;
    let mut vol = 0.;
    let mut current = f64::NAN;
    for (i, bar) in bars.iter().enumerate() {
        let key = anchor_key(trading_day(zone, bar.time, start), anchor);
        if key != current {
            pv = 0.;
            vol = 0.;
            current = key;
        }
        let price = source_value(bar, source);
        let volume = bar.volume.unwrap_or(0.);
        if !price.is_finite() || !volume.is_finite() || volume < 0. {
            continue;
        }
        pv += price * volume;
        vol += volume;
        if vol > 0. {
            out[i] = Some(pv / vol);
        }
    }
    Ok(out)
}

/// Fixtures and independent reference implementations shared by the study
/// tests (tests/study-reference.mjs).
#[cfg(test)]
pub(crate) mod fixtures {
    use crate::types::Bar;
    use chrono::{TimeZone as _, Timelike};

    pub const MINUTE: f64 = 60_000.;
    pub const HOUR: f64 = 3_600_000.;
    pub const DAY: f64 = 86_400_000.;

    pub fn is_num(value: Option<f64>) -> bool {
        value.is_some_and(f64::is_finite)
    }

    /// The tests' LCG, as JavaScript computes it in doubles.
    pub struct Lcg(f64);

    impl Lcg {
        pub fn new(seed: f64) -> Lcg {
            Lcg(seed)
        }

        pub fn next(&mut self) -> f64 {
            let product = self.0 * 1103515245. + 12345.;
            let int = (product as u64) & 0x7fff_ffff;
            self.0 = int as f64;
            self.0 / 2147483647.
        }
    }

    pub fn seeded_walk(count: usize, start: f64, volatility: f64, seed: f64) -> Vec<f64> {
        let mut random = Lcg::new(seed);
        let mut price = start;
        (0..count)
            .map(|_| {
                price += (random.next() - 0.5) * volatility;
                price
            })
            .collect()
    }

    /// A price on an exact cent grid moving by at most two cents a bar.
    pub fn cent_ticks(count: usize, start: f64, seed: f64) -> Vec<f64> {
        let mut random = Lcg::new(seed);
        let mut cents = crate::studies::js::round(start * 100.);
        (0..count)
            .map(|_| {
                cents += crate::studies::js::round((random.next() - 0.5) * 4.);
                cents / 100.
            })
            .collect()
    }

    pub fn bars_from(closes: &[f64], start: f64, step: f64) -> Vec<Bar> {
        closes
            .iter()
            .enumerate()
            .map(|(i, &close)| {
                let finite = close.is_finite();
                Bar {
                    time: start + i as f64 * step,
                    open: if finite { close - 0.25 } else { close },
                    high: if finite { close + 0.5 } else { close },
                    low: if finite { close - 0.75 } else { close },
                    close,
                    volume: Some(100. + (i % 7) as f64 * 10.),
                }
            })
            .collect()
    }

    pub fn bars(closes: &[f64]) -> Vec<Bar> {
        bars_from(closes, 0., MINUTE)
    }

    /// Drop gaps, run `kernel`, and put the results back where the finite
    /// samples were.
    fn skip_gaps(values: &[f64], kernel: impl Fn(&[f64]) -> Vec<Option<f64>>) -> Vec<Option<f64>> {
        let mut index = Vec::new();
        let mut finite = Vec::new();
        for (i, &value) in values.iter().enumerate() {
            if value.is_finite() {
                index.push(i);
                finite.push(value);
            }
        }
        let inner = kernel(&finite);
        let mut out = vec![None; values.len()];
        for (j, value) in inner.into_iter().enumerate() {
            out[index[j]] = value;
        }
        out
    }

    pub fn ref_sma(values: &[f64], length: usize) -> Vec<Option<f64>> {
        skip_gaps(values, |xs| {
            (0..xs.len())
                .map(|i| {
                    if i + 1 < length {
                        return None;
                    }
                    let mut sum = 0.;
                    for x in &xs[i + 1 - length..=i] {
                        sum += x;
                    }
                    Some(sum / length as f64)
                })
                .collect()
        })
    }

    pub fn ref_ema(values: &[f64], length: usize) -> Vec<Option<f64>> {
        skip_gaps(values, |xs| {
            let mut out = vec![None; xs.len()];
            if xs.len() < length {
                return out;
            }
            let mut prev = xs[..length].iter().sum::<f64>() / length as f64;
            out[length - 1] = Some(prev);
            for i in length..xs.len() {
                prev = (xs[i] - prev) * (2. / (length as f64 + 1.)) + prev;
                out[i] = Some(prev);
            }
            out
        })
    }

    pub fn ref_rsi(values: &[f64], length: usize) -> Vec<Option<f64>> {
        skip_gaps(values, |xs| {
            let mut out = vec![None; xs.len()];
            if xs.len() <= length {
                return out;
            }
            let l = length as f64;
            let (mut gain, mut loss) = (0., 0.);
            for i in 1..=length {
                let change = xs[i] - xs[i - 1];
                gain += change.max(0.);
                loss += (-change).max(0.);
            }
            gain /= l;
            loss /= l;
            let rsi = |gain: f64, loss: f64| if loss == 0. { 100. } else { 100. - 100. / (1. + gain / loss) };
            out[length] = Some(rsi(gain, loss));
            for i in length + 1..xs.len() {
                let change = xs[i] - xs[i - 1];
                gain = (gain * (l - 1.) + change.max(0.)) / l;
                loss = (loss * (l - 1.) + (-change).max(0.)) / l;
                out[i] = Some(rsi(gain, loss));
            }
            out
        })
    }

    pub fn ref_stdev(values: &[f64], length: usize) -> Vec<Option<f64>> {
        skip_gaps(values, |xs| {
            (0..xs.len())
                .map(|i| {
                    if i + 1 < length {
                        return None;
                    }
                    let window = &xs[i + 1 - length..=i];
                    let mean = window.iter().sum::<f64>() / length as f64;
                    Some((window.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / length as f64).sqrt())
                })
                .collect()
        })
    }

    pub struct RefBands {
        pub mid: Vec<Option<f64>>,
        pub upper: Vec<Option<f64>>,
        pub lower: Vec<Option<f64>>,
    }

    pub fn ref_bollinger(values: &[f64], length: usize, mult: f64) -> RefBands {
        let mid = ref_sma(values, length);
        let dev = ref_stdev(values, length);
        let band = |sign: f64| -> Vec<Option<f64>> {
            mid.iter().zip(&dev).map(|(m, d)| m.map(|m| m + sign * mult * d.unwrap_or(f64::NAN))).collect()
        };
        RefBands { upper: band(1.), lower: band(-1.), mid }
    }

    pub struct RefMacd {
        pub macd: Vec<Option<f64>>,
        pub signal: Vec<Option<f64>>,
        pub hist: Vec<Option<f64>>,
    }

    pub fn ref_macd(values: &[f64], fast: usize, slow: usize, signal: usize) -> RefMacd {
        let f = ref_ema(values, fast);
        let s = ref_ema(values, slow);
        let line: Vec<Option<f64>> = f.iter().zip(&s).map(|(f, s)| Some((*f)? - (*s)?)).collect();
        let sig = ref_ema(&line.iter().map(|v| v.unwrap_or(f64::NAN)).collect::<Vec<_>>(), signal);
        let hist = line.iter().zip(&sig).map(|(v, s)| Some((*v)? - (*s)?)).collect();
        RefMacd { macd: line, signal: sig, hist }
    }

    /// Local calendar day + minutes of an instant, straight from the tz
    /// tables (the tests' `Intl` clock; no library code).
    pub fn local_clock(time: f64, zone: &str) -> (f64, f64) {
        let tz: chrono_tz::Tz = zone.parse().unwrap_or(chrono_tz::UTC);
        let local = tz.timestamp_millis_opt(time as i64).unwrap();
        let epoch = chrono::NaiveDate::from_ymd_opt(1970, 1, 1).unwrap();
        let day = (local.date_naive() - epoch).num_days() as f64;
        (day, f64::from(local.hour() * 60 + local.minute()))
    }

    /// Session VWAP by brute force: reset whenever the trading day changes.
    pub fn ref_vwap(bars: &[Bar], zone: &str, session_start_minutes: f64) -> Vec<Option<f64>> {
        let mut key = None;
        let (mut pv, mut volume) = (0., 0.);
        bars.iter()
            .map(|bar| {
                let (day, minutes) = local_clock(bar.time, zone);
                let day = if minutes >= session_start_minutes { day } else { day - 1. };
                if key != Some(day) {
                    key = Some(day);
                    pv = 0.;
                    volume = 0.;
                }
                let price = (bar.high + bar.low + bar.close) / 3.;
                let v = bar.volume.unwrap_or(f64::NAN);
                pv += price * v;
                volume += v;
                (volume > 0.).then(|| pv / volume)
            })
            .collect()
    }

    /// `Date.parse(iso)`.
    pub fn parse_time(iso: &str) -> f64 {
        chrono::DateTime::parse_from_rfc3339(iso).unwrap().timestamp_millis() as f64
    }

    pub fn assert_series(actual: &[Option<f64>], expected: &[Option<f64>], label: &str, tolerance: f64) {
        assert_eq!(actual.len(), expected.len(), "{label}: length");
        for (i, (a, e)) in actual.iter().zip(expected).enumerate() {
            match e {
                None => assert_eq!(*a, None, "{label}[{i}] is a gap/warm-up (got {a:?})"),
                Some(e) => {
                    assert!(is_num(*a), "{label}[{i}] is finite (got {a:?})");
                    let a = a.unwrap();
                    let scale = e.abs().max(1.);
                    assert!((a - e).abs() <= tolerance * scale, "{label}[{i}]: {a} vs reference {e}");
                }
            }
        }
    }

    pub const STOCKCHARTS_EMA_CLOSES: [f64; 30] = [
        22.27, 22.19, 22.08, 22.17, 22.18, 22.13, 22.23, 22.43, 22.24, 22.29, 22.15, 22.39, 22.38, 22.61, 23.36, 24.05,
        23.75, 23.83, 23.95, 23.63, 23.82, 23.87, 23.65, 23.19, 23.10, 23.33, 22.68, 23.10, 22.40, 22.17,
    ];
    pub const STOCKCHARTS_EMA10: [f64; 21] = [
        22.22, 22.21, 22.24, 22.27, 22.33, 22.52, 22.80, 22.97, 23.13, 23.28, 23.34, 23.43, 23.51, 23.53, 23.47, 23.40,
        23.39, 23.26, 23.23, 23.08, 22.92,
    ];
    pub const STOCKCHARTS_RSI_CLOSES: [f64; 33] = [
        44.3389, 44.0902, 44.1497, 43.6124, 44.3278, 44.8264, 45.0955, 45.4245, 45.8433, 46.0826, 45.8931, 46.0328,
        45.6140, 46.2820, 46.2820, 46.0028, 46.0328, 46.4116, 46.2222, 45.6439, 46.2122, 46.2521, 45.7137, 46.4515,
        45.7835, 45.3548, 44.0288, 44.1783, 44.2181, 44.5672, 43.4205, 42.6628, 43.1314,
    ];
    pub const STOCKCHARTS_RSI14: [f64; 19] = [
        70.53, 66.32, 66.55, 69.41, 66.36, 57.97, 62.93, 63.26, 56.06, 62.38, 54.71, 50.42, 39.99, 41.46, 41.87, 45.46,
        37.30, 33.08, 37.77,
    ];

    pub fn walk() -> Vec<f64> {
        seeded_walk(400, 6400., 40., 42.)
    }

    pub fn flat() -> Vec<f64> {
        vec![101.25; 60]
    }

    pub fn negative() -> Vec<f64> {
        seeded_walk(200, -40., 3., 7.).into_iter().enumerate().map(|(i, v)| if i % 17 == 0 { 0. } else { v }).collect()
    }

    pub fn short() -> Vec<f64> {
        vec![10., 11., 9.]
    }

    pub fn with_gap() -> Vec<f64> {
        walk().into_iter().enumerate().map(|(i, v)| if i == 250 { f64::NAN } else { v }).collect()
    }

    pub fn fixtures() -> Vec<(&'static str, Vec<f64>)> {
        vec![("walk", walk()), ("flat", flat()), ("negative", negative()), ("short", short()), ("gap", with_gap())]
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::*;
    use super::*;

    // tests/study-reference.mjs: "EMA(10) and RSI(14) match StockCharts'
    // published worked examples".
    #[test]
    fn ema_and_rsi_match_stockcharts() {
        let ema = ema(&STOCKCHARTS_EMA_CLOSES, 10.);
        for (i, expected) in STOCKCHARTS_EMA10.iter().enumerate() {
            let value = ema[i + 9].unwrap();
            assert!((value - expected).abs() < 0.006, "EMA10[{}] {value} ≈ {expected}", i + 9);
        }
        let rsi = rsi(&STOCKCHARTS_RSI_CLOSES, 14.);
        for (i, expected) in STOCKCHARTS_RSI14.iter().enumerate() {
            let value = rsi[i + 14].unwrap();
            assert!((value - expected).abs() < 0.006, "RSI14[{}] {value} ≈ {expected}", i + 14);
        }
        assert_eq!(rsi[13], None, "RSI warm-up is null");
    }

    // The kernel part of "every built-in matches its reference …".
    #[test]
    fn kernels_match_references_on_every_fixture() {
        for (name, closes) in fixtures() {
            assert_series(&sma(&closes, 20.), &ref_sma(&closes, 20), &format!("sma {name}"), 1e-9);
            assert_series(&ema(&closes, 9.), &ref_ema(&closes, 9), &format!("ema {name}"), 1e-9);
            assert_series(&rsi(&closes, 14.), &ref_rsi(&closes, 14), &format!("rsi {name}"), 1e-9);
            assert_series(&stdev(&closes, 20.), &ref_stdev(&closes, 20), &format!("stdev {name}"), 1e-9);
            let bands = bollinger(&closes, 20., 2.);
            let reference = ref_bollinger(&closes, 20, 2.);
            assert_series(&bands.upper, &reference.upper, &format!("bollinger upper {name}"), 1e-9);
            let line = macd(&closes, 12., 26., 9.);
            let reference = ref_macd(&closes, 12, 26, 9);
            assert_series(&line.hist, &reference.hist, &format!("macd hist {name}"), 1e-9);
        }
        // A flat series has zero spread: the bands sit exactly on the basis.
        let flat = flat();
        let flat_bands = bollinger(&flat, 20., 2.);
        assert_eq!(stdev(&flat, 20.)[40], Some(0.), "flat stdev is exactly 0");
        assert_eq!(flat_bands.upper[40], flat_bands.mid[40]);
        assert_eq!(rsi(&flat, 14.)[30], Some(100.), "RSI of an unchanged series follows Wilder's avgLoss = 0 rule");
        // Short history: only warm-up.
        assert_eq!(ema(&short(), 9.), vec![None, None, None]);
        assert_eq!(macd(&short(), 12., 26., 9.).macd, vec![None, None, None]);
    }

    // "zero and negative closes are values, not placeholders".
    #[test]
    fn zero_and_negative_closes_are_values() {
        let bars: Vec<Bar> = [-37.63, 0., 10.]
            .iter()
            .enumerate()
            .map(|(i, &close)| Bar { time: i as f64 * DAY, open: 5., high: 11., low: -40., close, volume: Some(1.) })
            .collect();
        assert_eq!(closes_from_bars(&bars), vec![-37.63, 0., 10.]);
        assert_eq!(crate::studies::js::to_fixed(sma(&[-37.63, 0., 10.], 3.)[2].unwrap(), 2), "-9.21");
        let ema = ema(&[-5., -4., -6., -3.], 2.);
        let rounded: Vec<Option<f64>> = ema.iter().map(|v| v.map(|v| (v * 1e6).round() / 1e6)).collect();
        assert_eq!(rounded, vec![None, Some(-4.5), Some(-5.5), Some(-3.833333)]);
    }

    // The kernel part of "a NaN bar is a gap": non-numeric fields from a
    // feed are gaps too.
    #[test]
    fn non_numeric_fields_are_gaps() {
        let bars = bars(&[1., 2., f64::NAN, 4., 5.]);
        assert_eq!(sma(&closes_from_bars(&bars), 2.), vec![None, Some(1.5), None, Some(3.), Some(4.5)]);
        let no_volume = Bar { time: 0., open: 1., high: 1., low: 1., close: 1., volume: None };
        assert!(source_value(&no_volume, StudySource::Volume).is_nan(), "a missing volume is a gap");
        assert_eq!(offset_series(vec![Some(1.), Some(2.), Some(3.)], 1.), vec![None, Some(1.), Some(2.)]);
        assert_eq!(offset_series(vec![Some(1.), Some(2.), Some(3.)], -2.), vec![Some(3.), None, None]);
    }

    /// Corrected two-pass mean and population deviation of every full
    /// window: the accurate reference.
    fn ref_windows(values: &[f64], length: usize) -> (Vec<Option<f64>>, Vec<Option<f64>>) {
        let mut mean = vec![None; values.len()];
        let mut dev = vec![None; values.len()];
        let l = length as f64;
        for i in length - 1..values.len() {
            let window = &values[i + 1 - length..=i];
            let m = window.iter().sum::<f64>() / l;
            let (mut squares, mut residual) = (0., 0.);
            for x in window {
                let d = x - m;
                squares += d * d;
                residual += d;
            }
            mean[i] = Some(m + residual / l);
            dev[i] = Some(((squares - residual * residual / l).max(0.) / l).sqrt());
        }
        (mean, dev)
    }

    /// Every sample within `tolerance` of the reference relative to that
    /// sample's own magnitude (no floor of 1), and exactly 0 where the
    /// reference is 0.
    fn assert_relative(actual: &[Option<f64>], expected: &[Option<f64>], label: &str, tolerance: f64) {
        assert_eq!(actual.len(), expected.len(), "{label}: length");
        for (i, (a, e)) in actual.iter().zip(expected).enumerate() {
            match e {
                None | Some(0.) => assert_eq!(a, e, "{label}[{i}]"),
                Some(e) => {
                    let error = (a.unwrap() - e).abs() / e.abs();
                    assert!(error <= tolerance, "{label}[{i}]: {a:?} vs reference {e} (relative error {error:e})");
                }
            }
        }
    }

    /// Stdev to 1e-9 of itself, the basis to 1e-12, and each band to 1e-9 of
    /// its width (plus the level's rounding).
    fn assert_bands(values: &[f64], length: usize, label: &str) {
        let (mean, dev) = ref_windows(values, length);
        let l = length as f64;
        assert_relative(&stdev(values, l), &dev, &format!("{label} stdev({length})"), 1e-9);
        assert_relative(&sma(values, l), &mean, &format!("{label} sma({length})"), 1e-12);
        let bands = bollinger(values, l, 2.);
        assert_relative(&bands.mid, &mean, &format!("{label} basis({length})"), 1e-12);
        for i in length - 1..values.len() {
            let (m, d) = (mean[i].unwrap(), dev[i].unwrap());
            for (band, sign) in [(&bands.upper, 1.), (&bands.lower, -1.)] {
                let expected = m + sign * 2. * d;
                let allowed = 1e-9 * 2. * d + 4. * f64::EPSILON * expected.abs();
                let value = band[i].unwrap();
                assert!((value - expected).abs() <= allowed, "{label} band({length})[{i}]: {value} vs reference {expected}");
            }
        }
    }

    // "rolling stdev and bands stay exact through cancellation: price level,
    // bad prints, level changes".
    #[test]
    fn rolling_bands_stay_exact_through_cancellation() {
        // BTC-like: 60 000 with cent ticks. The spread is ~1e-7 of the level;
        // L=2 windows are often exactly flat and must read exactly 0.
        let btc = cent_ticks(20_000, 60_000., 5.);
        assert_bands(&btc, 20, "cent ticks at 60k");
        assert_bands(&btc, 2, "cent ticks at 60k");

        // One bad print (1e9, and a 10000x spike) in a 50k series: the bands
        // are exact while it is in the window and the moment it leaves.
        let noise: Vec<f64> = (0..50_000).map(|i| 50_000. + ((i * 7919) % 500) as f64 / 100.).collect();
        let spike: Vec<f64> = noise.iter().enumerate().map(|(i, &v)| if i == 25_000 { 1e9 } else { v }).collect();
        assert_bands(&spike, 20, "1e9 spike");
        let big: Vec<f64> = noise.iter().enumerate().map(|(i, &v)| if i == 25_000 { v * 10_000. } else { v }).collect();
        assert_bands(&big, 20, "10000x spike");
        assert!(stdev(&spike, 20.)[25_020].unwrap() > 1., "the deviation recovers as soon as the spike leaves the window");

        // Recurring spikes on a price near 1: the plain SMA stays exact
        // between them.
        let sawtooth: Vec<f64> =
            (0..6_000).map(|i| if i % 97 == 0 { 1e7 } else { 1. + ((i * 31) % 1000) as f64 / 1e6 }).collect();
        assert_bands(&sawtooth, 20, "recurring spikes");

        // A 1000:1 level change (a rebase or a unit change mid-history).
        let rebase: Vec<f64> = (0..6_000)
            .map(|i| {
                let (level, scale) = if i < 3_000 { (60_000., 20.) } else { (60., 20_000.) };
                level + ((i * 7919) % 1000) as f64 / scale
            })
            .collect();
        assert_bands(&rebase, 20, "1000:1 rebase");
        assert_bands(&rebase, 200, "1000:1 rebase");

        // A volatile stretch followed by a flat one: exactly zero spread,
        // bands on the basis.
        let mut settle = seeded_walk(300, 1_000., 50., 4.);
        settle.extend(std::iter::repeat_n(1_000.1, 60));
        let settled = bollinger(&settle, 20., 2.);
        let deviation = stdev(&settle, 20.);
        for (i, d) in deviation.iter().enumerate().skip(300 + 19) {
            assert_eq!(*d, Some(0.), "flat window {i} has zero deviation");
            assert_eq!(settled.upper[i], settled.mid[i], "flat window {i} upper band sits on the basis");
        }
    }

    // "rolling stdev is O(n): matches the naive definition and is
    // window-length independent". The timings are only meaningful (and only
    // asserted) in an optimised build.
    #[test]
    fn rolling_stdev_is_linear() {
        // 1e-9 relative to the naive two-pass result, far from zero and on a
        // long walk.
        let offset = seeded_walk(5_000, 50_000., 25., 3.);
        assert_series(&stdev(&offset, 20.), &ref_stdev(&offset, 20), "stdev(20) near 50k", 1e-9);
        let long = seeded_walk(200_000, 100., 0.5, 9.);
        let fast = stdev(&long, 50.);
        for i in (49..long.len()).step_by(997) {
            let window = &long[i - 49..=i];
            let mean = window.iter().sum::<f64>() / 50.;
            let naive = (window.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / 50.).sqrt();
            assert!((fast[i].unwrap() - naive).abs() <= 1e-9 * naive, "stdev[{i}] {:?} vs {naive}", fast[i]);
        }
        if cfg!(debug_assertions) {
            return;
        }
        let big: Vec<f64> = (0..100_000).map(|i| 50_000. + (i as f64 / 10.).sin() * 100. + (i % 13) as f64).collect();
        let best = |length: f64| {
            (0..15)
                .map(|_| {
                    let started = std::time::Instant::now();
                    std::hint::black_box(bollinger(&big, length, 2.));
                    started.elapsed().as_secs_f64() * 1000.
                })
                .fold(f64::INFINITY, f64::min)
        };
        best(200.);
        let (bb20, bb200, bb500) = (best(20.), best(200.), best(500.));
        assert!(bb200 < 25., "bollinger(100k, 200) takes {bb200:.2} ms (< 25 ms)");
        assert!(bb500 < bb20 * 2. + 1., "cost does not grow with the window length ({bb20:.2} / {bb500:.2} ms)");
    }

    // The kernel parts of the VWAP tests.
    #[test]
    fn vwap_kernel() {
        let at = |iso: &str, typical: f64| Bar {
            time: parse_time(iso),
            open: typical,
            high: typical,
            low: typical,
            close: typical,
            volume: Some(1.),
        };
        let asx = [at("2024-01-14T23:00:00Z", 100.), at("2024-01-15T00:00:00Z", 102.)];
        assert_eq!(
            vwap(&asx, &VwapOptions::default()).unwrap(),
            vec![Some(100.), Some(102.)],
            "without a session, UTC days still apply"
        );

        let flat = |time: f64, price: f64, volume: f64| Bar { time, open: price, high: price, low: price, close: price, volume: Some(volume) };
        let bars = [flat(0., 10., 5.), flat(MINUTE, 30., 0.), flat(2. * MINUTE, 40., 5.)];
        assert_eq!(
            vwap(&bars, &VwapOptions::default()).unwrap(),
            vec![Some(10.), Some(10.), Some(25.)],
            "a no-volume bar carries the running VWAP"
        );
        let error = vwap(&bars, &VwapOptions { session: Some("9:30 to 4".into()), ..Default::default() }).unwrap_err();
        assert!(error.contains("unrecognised session \"9:30 to 4\""), "{error}");
        let error = vwap(&bars, &VwapOptions { timezone: Some("Mars/Olympus".into()), ..Default::default() }).unwrap_err();
        assert!(error.contains("Unknown time zone"), "{error}");

        // Multi-segment sessions anchor on the first segment's start.
        let lunch = [
            at("2024-05-06T09:30:00+08:00", 10.),
            at("2024-05-06T13:30:00+08:00", 20.),
            at("2024-05-07T09:00:00+08:00", 30.),
            at("2024-05-07T09:30:00+08:00", 40.),
        ];
        let hk = |session: &str| VwapOptions {
            timezone: Some("Asia/Hong_Kong".into()),
            session: Some(session.into()),
            ..Default::default()
        };
        assert_eq!(vwap(&lunch, &hk("0930-1200,1300-1600:23456")).unwrap(), vec![Some(10.), Some(15.), Some(20.), Some(40.)]);
        assert_eq!(vwap(&lunch, &hk("0000-0000")).unwrap(), vec![Some(10.), Some(15.), Some(30.), Some(35.)]);

        assert_eq!(parse_session_start(Some("1700-1600")), Some(SessionStart { minutes: 1020., overnight: true }));
        assert_eq!(parse_session_start(Some("24X7")), Some(SessionStart { minutes: 0., overnight: false }));
        assert_eq!(parse_session_start(Some("0000-2400")), Some(SessionStart { minutes: 0., overnight: false }));
        assert_eq!(parse_session_start(Some("2400-0100")), None);
    }
}
