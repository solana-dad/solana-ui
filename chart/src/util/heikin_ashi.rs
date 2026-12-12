//! Port of raze-charts `src/util/heikinAshi.ts`.
//!
//! Heikin-Ashi transform of a bar series (pure, no side effects).
//!
//! Any finite price is valid, including zero and negative values. A bar whose
//! close is not a finite number is whitespace: it is passed through unchanged
//! (so indices stay aligned with the source) and does not seed the next bar.

use crate::types::Bar;

pub fn heikin_ashi(bars: &[Bar]) -> Vec<Bar> {
    let mut out: Vec<Bar> = Vec::with_capacity(bars.len());
    let mut started = false;
    let mut prev_open = 0.;
    let mut prev_close = 0.;
    for b in bars {
        let c = b.close;
        if !c.is_finite() {
            out.push(*b);
            continue;
        }
        let o = if b.open.is_finite() { b.open } else { c };
        let h = if b.high.is_finite() { b.high } else { o.max(c) };
        let l = if b.low.is_finite() { b.low } else { o.min(c) };
        let close = (o + h + l + c) / 4.;
        let open = if started { (prev_open + prev_close) / 2. } else { (o + c) / 2. };
        let high = h.max(open).max(close);
        let low = l.min(open).min(close);
        out.push(Bar { time: b.time, open, high, low, close, volume: b.volume });
        started = true;
        prev_open = open;
        prev_close = close;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bar(time: f64, open: f64, high: f64, low: f64, close: f64) -> Bar {
        Bar { time, open, high, low, close, volume: Some(100.) }
    }

    // price-axis.mjs: "Heikin-Ashi keeps negative lows and passes whitespace through".
    #[test]
    fn negative_lows_and_whitespace() {
        let bars = [
            bar(0., -5., -2., -9., -3.),
            bar(1., -3., 1., -4., 0.),
            Bar { time: 2., open: f64::NAN, high: f64::NAN, low: f64::NAN, close: f64::NAN, volume: None },
            bar(3., 0., 2., -1., 1.),
        ];
        let ha = heikin_ashi(&bars);
        assert_eq!(ha.len(), 4);
        assert_eq!(ha[0].low, -9., "negative low preserved");
        assert_eq!(ha[1].low, (-4f64).min(ha[1].open).min(ha[1].close));
        assert!(ha[2].close.is_nan(), "whitespace stays whitespace");
        assert_eq!(ha[3].open, (ha[1].open + ha[1].close) / 2., "whitespace does not seed the next bar");

        // A deterministic walk stands in for the test's random `walk(50, 100, 120)`.
        let positive: Vec<Bar> = (0..50)
            .map(|i| {
                let base = 110. + (f64::from(i) / 3.).sin() * 10.;
                bar(f64::from(i) * 60_000., base, base + 2., base - 2.5, base + 0.7)
            })
            .collect();
        let mut legacy = Vec::new();
        let (mut po, mut pc) = (0., 0.);
        for (i, b) in positive.iter().enumerate() {
            let close = (b.open + b.high + b.low + b.close) / 4.;
            let open = if i == 0 { (b.open + b.close) / 2. } else { (po + pc) / 2. };
            legacy.push(Bar { time: b.time, open, high: b.high.max(open).max(close), low: b.low.min(open).min(close), close, volume: b.volume });
            po = open;
            pc = close;
        }
        assert_eq!(heikin_ashi(&positive), legacy, "positive data is unchanged");
    }
}
