//! Port of raze-charts `src/engine/seriesTransform.ts`.
//!
//! Main-series bar transforms (Heikin-Ashi today). The renderer asks for the
//! bars a chart style paints; styles without a transform paint the source bars
//! directly.

use crate::core::context::ChartStyle;
use crate::types::{Bar, ChartStyleName};
use crate::util::heikin_ashi::heikin_ashi;

/// Pure function from the source series to the painted series.
pub type SeriesTransformFn = fn(&[Bar]) -> Vec<Bar>;

/// The transform a chart style paints through, or `None` when it paints the source bars.
pub fn series_transform_for(style: ChartStyle) -> Option<SeriesTransformFn> {
    match style {
        ChartStyleName::HeikinAshi => Some(heikin_ashi),
        _ => None,
    }
}

/// What the cached output was computed from: the TypeScript keys it by the
/// source array's identity, which a Rust slice does not have; the length and
/// the ends tell a replaced series apart, and data events call `invalidate()`
/// for in-place forming-bar updates as there.
#[derive(Debug, Clone, Copy, PartialEq)]
struct SourceKey {
    len: usize,
    first: f64,
    last: f64,
    last_close: f64,
}

fn key_of(bars: &[Bar]) -> SourceKey {
    SourceKey {
        len: bars.len(),
        first: bars.first().map_or(f64::NAN, |b| b.time),
        last: bars.last().map_or(f64::NAN, |b| b.time),
        last_close: bars.last().map_or(f64::NAN, |b| b.close),
    }
}

/// Caches the transformed series between frames. Pointer-driven repaints
/// reuse the transformed bars (O(visible bars) per frame).
#[derive(Debug, Default)]
pub struct SeriesTransformCache {
    style: Option<ChartStyle>,
    source: Option<SourceKey>,
    output: Option<Vec<Bar>>,
    /// The last resolve went through a transform.
    transformed: bool,
}

impl SeriesTransformCache {
    pub fn new() -> SeriesTransformCache {
        SeriesTransformCache::default()
    }

    /// Bring the cache up to `style` and `bars`, recomputing only when the
    /// style, the source or a data event invalidated it. Read the result with
    /// [`SeriesTransformCache::current`].
    pub fn resolve(&mut self, style: ChartStyle, bars: &[Bar]) {
        if Some(style) != self.style {
            self.invalidate();
            self.style = Some(style);
        }
        let Some(transform) = series_transform_for(style) else {
            self.transformed = false;
            return;
        };
        self.transformed = true;
        let key = key_of(bars);
        // A NaN in the key never equals: compare field by field with NaN as equal.
        let same = self.source.is_some_and(|k| {
            let eq = |a: f64, b: f64| a == b || (a.is_nan() && b.is_nan());
            k.len == key.len && eq(k.first, key.first) && eq(k.last, key.last) && eq(k.last_close, key.last_close)
        });
        if !same || self.output.is_none() {
            self.source = Some(key);
            self.output = Some(transform(bars));
        }
    }

    /// The series resolved most recently: the transform's output, or the
    /// source bars for a style without one. Empty after `invalidate()` until
    /// the next resolve.
    pub fn current<'a>(&'a self, source: &'a [Bar]) -> &'a [Bar] {
        if !self.transformed {
            return if self.style.is_some() { source } else { &[] };
        }
        self.output.as_deref().unwrap_or(&[])
    }

    /// Drop the cached transform; the next resolve() recomputes it.
    pub fn invalidate(&mut self) {
        self.source = None;
        self.output = None;
        self.transformed = false;
        self.style = None;
    }
}
