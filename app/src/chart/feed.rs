//! What the chart is fed: the engine's candles and trades, as the widget's
//! datafeed would hand them.
//!
//! - **History**: `getCandles` of the newest page (1,000 buckets), asked
//!   again at the timeframe's pace and merged by time; an older page each
//!   time the chart scrolls near its oldest bar (`Chart::take_history_request`).
//!   The server sends only the buckets that traded: an older page that comes
//!   back empty is a quiet stretch, and the page before it is asked, wider,
//!   up to [`EMPTY_PAGES`] times; a newest page that comes back empty starts
//!   that walk at once. A page served at a coarser bucket than asked is where
//!   the server stops keeping this resolution: the history ends there.
//! - **Live**: the market's trades on the tape move the forming bar, or open
//!   the next one, between two fetches. The chart joins the bars
//!   (`Chart::set_continuous`) without filling the buckets that did not trade
//!   (`Chart::set_fill`): nothing is drawn while the market is quiet.
//! - **Marks**: the active wallet's own trades on their bars; the launch and
//!   the migration on the time axis.
//!
//! Prices are the server's SOL prices in dollars at what SOL was worth then:
//! a bar at its bucket's USD volume over its SOL volume, a live trade at its
//! own `priceUsd`; SOL's price now only where neither says. Times `scale`:
//! the supply once known, so the axis reads the market cap in dollars, as the
//! token desk always did; 1 before. A perp's prices are dollars already.

use std::collections::{HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use dad_chart::chart::Chart;
use dad_chart::types::{Bar, Mark, MarkColor, MarkConstColor, TimescaleMark};
use dad_desktop_engine::api::{Answer, Candle, Trade};
use dad_desktop_engine::{Engine, Query};

/// Buckets of the newest page.
const LATEST: u32 = 1_000;
/// Trades remembered as applied to a bar, for the tape's repeats.
const APPLIED: usize = 4_096;
/// Empty older pages in a row before the history is taken to have ended.
const EMPTY_PAGES: u32 = 8;
/// Buckets of an older page asked past an empty one.
const WIDE_PAGE: u32 = 5_000;

/// A chart resolution (TradingView's `1S`, `5`, `60`, `1D`) as the server's
/// `tf` (`1s`, `5m`, `1h`, `1d`). `None` for one it does not serve.
pub fn server_tf(resolution: &str) -> Option<&'static str> {
    Some(match resolution {
        "1S" => "1s",
        "5S" => "5s",
        "15S" => "15s",
        "30S" => "30s",
        "1" => "1m",
        "3" => "3m",
        "5" => "5m",
        "15" => "15m",
        "30" => "30m",
        "60" => "1h",
        "120" => "2h",
        "240" => "4h",
        "720" => "12h",
        "1D" => "1d",
        "1W" => "1w",
        "1M" => "1M",
        _ => return None,
    })
}

/// The resolutions the chart offers, in the header's order.
pub const RESOLUTIONS: [&str; 16] =
    ["1S", "5S", "15S", "30S", "1", "3", "5", "15", "30", "60", "120", "240", "720", "1D", "1W", "1M"];

/// One bucket of a resolution, in milliseconds (months as 30 days, as the
/// server buckets them only for the forming bar's arithmetic).
pub fn bucket_ms(resolution: &str) -> i64 {
    let (digits, unit) = resolution.split_at(resolution.trim_end_matches(char::is_alphabetic).len());
    let n: i64 = digits.parse().unwrap_or(1).max(1);
    n * match unit {
        "S" => 1_000,
        "D" => 86_400_000,
        "W" => 7 * 86_400_000,
        "M" => 30 * 86_400_000,
        _ => 60_000,
    }
}

/// The start of the bucket holding `t`: epoch-aligned, as the server's are;
/// months are calendar months in UTC.
pub fn bucket_start(t: i64, resolution: &str) -> i64 {
    if resolution.ends_with('M') {
        use chrono::{Datelike, TimeZone, Utc};
        let Some(d) = Utc.timestamp_millis_opt(t).single() else { return t };
        let n = bucket_ms(resolution) / (30 * 86_400_000);
        let months = d.year() as i64 * 12 + d.month0() as i64;
        let start = months - months.rem_euclid(n.max(1));
        return Utc
            .with_ymd_and_hms(start.div_euclid(12) as i32, start.rem_euclid(12) as u32 + 1, 1, 0, 0, 0)
            .single()
            .map_or(t, |d| d.timestamp_millis());
    }
    let bucket = bucket_ms(resolution);
    t - t.rem_euclid(bucket)
}

/// How often the newest page is asked again.
pub fn refresh_every(resolution: &str) -> Duration {
    match bucket_ms(resolution) {
        ms if ms < 60_000 => Duration::from_secs(3),
        ms if ms <= 300_000 => Duration::from_secs(10),
        _ => Duration::from_secs(30),
    }
}

pub struct ChartFeed {
    pub market: String,
    /// `Some("perp")` for a perp market.
    pub kind: Option<&'static str>,
    pub resolution: String,
    /// The dollar price times this is what the chart shows: the supply.
    pub scale: f64,
    /// SOL in dollars now, for a bucket or a trade that carries no rate.
    pub sol_usd: Option<f64>,
    /// The newest page applied (its answer's identity).
    applied_latest: Option<usize>,
    /// The older page asked for, until it arrives.
    pending: Option<Query>,
    /// Trades already in a bar.
    applied: HashSet<String>,
    order: VecDeque<String>,
    /// Older pages that came back empty, in a row.
    empty_pages: u32,
}

impl ChartFeed {
    pub fn new(market: String, kind: Option<&'static str>, resolution: String) -> ChartFeed {
        ChartFeed {
            market,
            kind,
            resolution,
            scale: 1.,
            sol_usd: None,
            applied_latest: None,
            pending: None,
            applied: HashSet::new(),
            order: VecDeque::new(),
            empty_pages: 0,
        }
    }

    fn query(&self, to_ms: Option<i64>, limit: u32) -> Option<Query> {
        Some(Query::Candles {
            market: self.market.clone(),
            tf: server_tf(&self.resolution)?,
            kind: self.kind,
            to_ms,
            limit,
        })
    }

    /// What one SOL was worth in a bucket: its USD volume over its SOL
    /// volume, SOL's price now where it traded none; 1 for a perp, whose
    /// prices are dollars.
    fn rate(&self, c: &Candle) -> f64 {
        if self.kind.is_some() {
            return 1.;
        }
        match c.vol_sol {
            Some(sol) if sol > 0. && c.vol_usd > 0. => c.vol_usd / sol,
            _ => self.sol_usd.unwrap_or(1.),
        }
    }

    /// A trade's price in dollars: its own `priceUsd`, else its SOL price at
    /// SOL's price now; a perp's as it is.
    fn trade_usd(&self, t: &Trade) -> f64 {
        match (self.kind, t.price_usd > 0.) {
            (Some(_), _) => t.price,
            (None, true) => t.price_usd,
            (None, false) => t.price * self.sol_usd.unwrap_or(1.),
        }
    }

    fn bar(&self, c: &Candle) -> Bar {
        let s = self.scale * self.rate(c);
        Bar {
            time: c.t as f64,
            open: c.o * s,
            high: c.h * s,
            low: c.l * s,
            close: c.c * s,
            volume: Some(c.vol_usd),
        }
    }

    fn bars(&self, answer: &Answer) -> Option<Vec<Bar>> {
        match answer {
            Answer::Candles(c) => Some(c.candles.iter().map(|c| self.bar(c)).collect()),
            _ => None,
        }
    }

    /// Another resolution: the bars go, the next tick loads the new ones.
    pub fn set_resolution(&mut self, chart: &mut Chart, resolution: &str) {
        if self.resolution == resolution {
            return;
        }
        self.resolution = resolution.to_string();
        self.applied_latest = None;
        self.pending = None;
        self.applied.clear();
        self.order.clear();
        self.empty_pages = 0;
        chart.context.resolution = resolution.to_string();
        chart.reset_data();
    }

    /// Another price scale (the supply became known, or changed): the bars
    /// are scaled in place, the view stays. SOL moving changes none of them:
    /// each is at its own time's rate.
    pub fn set_scale(&mut self, chart: &mut Chart, scale: f64) {
        if !(scale.is_finite() && scale > 0.) || (scale / self.scale - 1.).abs() < 0.02 {
            return;
        }
        let ratio = scale / self.scale;
        self.scale = scale;
        chart.scale_prices(ratio);
    }

    /// Fetch what the chart needs and hand it what arrived.
    pub fn tick(&mut self, engine: &Engine, chart: &mut Chart) {
        let Some(latest) = self.query(None, LATEST) else { return };
        let now = crate::fmt::now_ms();
        let snap = engine.query(&latest, refresh_every(&self.resolution));
        if let Some(answer) = snap.value.as_ref() {
            let id = Arc::as_ptr(answer) as usize;
            if self.applied_latest != Some(id) {
                self.applied_latest = Some(id);
                if let Some(bars) = self.bars(answer) {
                    chart.merge_latest(bars);
                }
            }
        }
        if self.pending.is_none() {
            if let Some(req) = chart.take_history_request() {
                self.pending = self.query(Some(req.to_ms as i64 - 1), req.count.min(5_000) as u32);
            } else if chart.loaded() && chart.context.bars.is_empty() && chart.has_more_history() {
                // Nothing traded in the newest page: the last trades are
                // further back.
                let before = now - LATEST as i64 * bucket_ms(&self.resolution) - 1;
                self.pending = self.query(Some(before), WIDE_PAGE);
            }
        }
        let Some(q) = self.pending.clone() else { return };
        // Asked once: an older page does not change.
        let snap = engine.query(&q, Duration::MAX);
        match snap.value.as_deref() {
            Some(Answer::Candles(page)) => {
                self.pending = None;
                let asked = server_tf(&self.resolution);
                if !page.tf_served.is_empty() && Some(page.tf_served.as_str()) != asked {
                    // Further back the server keeps coarser buckets only.
                    chart.prepend_history(Vec::new());
                } else if page.candles.is_empty() && self.empty_pages < EMPTY_PAGES {
                    // A quiet stretch: the page before it, wider.
                    self.empty_pages += 1;
                    if let Query::Candles { to_ms: Some(to), limit, .. } = q {
                        let before = to - limit as i64 * bucket_ms(&self.resolution) - 1;
                        self.pending = self.query(Some(before), WIDE_PAGE);
                    }
                } else {
                    self.empty_pages = 0;
                    chart.prepend_history(page.candles.iter().map(|c| self.bar(c)).collect());
                }
            }
            _ if snap.error.is_some() => {
                self.pending = None;
                chart.history_failed();
            }
            _ => {}
        }
    }

    /// The market's trades heard on the tape, newest first: each moves the
    /// forming bar, or opens the next one.
    pub fn live(&mut self, chart: &mut Chart, trades: &[Trade]) {
        if !chart.loaded() {
            return;
        }
        for t in trades.iter().rev() {
            if t.price <= 0. || t.signature.is_empty() || self.applied.contains(&t.signature) {
                continue;
            }
            self.applied.insert(t.signature.clone());
            self.order.push_back(t.signature.clone());
            if self.order.len() > APPLIED {
                if let Some(old) = self.order.pop_front() {
                    self.applied.remove(&old);
                }
            }
            let open = bucket_start(t.time, &self.resolution) as f64;
            let price = self.trade_usd(t) * self.scale;
            let bar = match chart.last_given_bar() {
                Some(last) if open == last.time => Bar {
                    high: last.high.max(price),
                    low: last.low.min(price),
                    close: price,
                    volume: Some(last.volume.unwrap_or(0.) + t.value_usd),
                    ..last
                },
                Some(last) if open > last.time => Bar {
                    time: open,
                    open: last.close,
                    high: last.close.max(price),
                    low: last.close.min(price),
                    close: price,
                    volume: Some(t.value_usd),
                },
                // A trade of a bar the fetch already holds.
                Some(_) => continue,
                // The first trade of a chart that had none.
                None => Bar { time: open, open: price, high: price, low: price, close: price, volume: Some(t.value_usd) },
            };
            chart.live_bar(bar);
        }
    }
}

/// The active wallet's trades as marks on their bars: a green B for a buy, a
/// red S for a sell.
pub fn trade_marks(trades: &[Trade], symbol: &str) -> Vec<Mark> {
    let mut out: Vec<Mark> = trades
        .iter()
        .filter(|t| !t.signature.is_empty())
        .map(|t| {
            let buy = t.is_buy();
            let tokens = t.spot.as_ref().map(|s| s.tokens).unwrap_or(0.);
            let sol = t.spot.as_ref().map(|s| s.sol).unwrap_or(0.);
            Mark {
                id: t.signature.clone(),
                time: (t.time / 1000) as f64,
                color: MarkColor::Const(if buy { MarkConstColor::Green } else { MarkConstColor::Red }),
                text: format!(
                    "{} {} {} for {} SOL",
                    if buy { "Bought" } else { "Sold" },
                    crate::fmt::num(tokens),
                    symbol,
                    crate::fmt::sol_bare(sol)
                ),
                label: if buy { "B".into() } else { "S".into() },
                label_font_color: "#ffffff".into(),
                min_size: 14.,
                border_width: None,
                hovered_border_width: None,
            }
        })
        .collect();
    out.sort_by(|a, b| a.time.total_cmp(&b.time));
    out
}

/// The launch and the migration on the time axis.
pub fn life_marks(launched_ms: Option<i64>, migrated: Option<(i64, String)>) -> Vec<TimescaleMark> {
    let mut out = Vec::new();
    if let Some(t) = launched_ms.filter(|t| *t > 0) {
        out.push(TimescaleMark {
            id: "launch".into(),
            time: (t / 1000) as f64,
            color: "blue".into(),
            label: "L".into(),
            tooltip: vec!["Launched".into()],
        });
    }
    if let Some((t, venue)) = migrated.filter(|(t, _)| *t > 0) {
        out.push(TimescaleMark {
            id: "migration".into(),
            time: (t / 1000) as f64,
            color: "green".into(),
            label: "M".into(),
            tooltip: vec![format!("Migrated to {venue}")],
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_offered_resolution_is_served() {
        for r in RESOLUTIONS {
            assert!(server_tf(r).is_some(), "{r}");
        }
        assert_eq!(bucket_ms("5S"), 5_000);
        assert_eq!(bucket_ms("240"), 4 * 3_600_000);
        assert_eq!(bucket_ms("1D"), 86_400_000);
    }

    /// A bar is in dollars at what SOL was worth in its own bucket, not at
    /// today's price; a live trade at its own.
    #[test]
    fn a_bar_is_priced_at_its_own_buckets_sol_price() {
        let near = |a: f64, b: f64| (a - b).abs() <= 1e-9 * b.abs();
        let mut feed = ChartFeed::new("mint".into(), None, "60".into());
        feed.scale = 1_000.;
        feed.sol_usd = Some(200.);
        // A week ago SOL was worth $100.
        let then = Candle { t: 0, o: 0.001, h: 0.003, l: 0.001, c: 0.002, vol_usd: 300., vol_sol: Some(3.) };
        let bar = feed.bar(&then);
        assert!(near(bar.open, 100.) && near(bar.high, 300.) && near(bar.close, 200.), "{bar:?}");
        // A bucket that says nothing of SOL: SOL's price now.
        assert!(near(feed.bar(&Candle { vol_sol: None, ..then }).open, 200.));
        let trade = Trade { price: 0.002, price_usd: 0.25, ..Trade::default() };
        assert!(near(feed.trade_usd(&trade) * feed.scale, 250.));
        assert!(near(feed.trade_usd(&Trade { price_usd: 0., ..trade.clone() }), 0.4));
        // A perp's prices are dollars already.
        let mut perp = ChartFeed::new("perp".into(), Some("perp"), "60".into());
        perp.sol_usd = Some(200.);
        assert!(near(perp.bar(&Candle { vol_sol: None, ..then }).open, 0.001));
        assert!(near(perp.trade_usd(&trade), 0.002));
    }

    #[test]
    fn a_trade_lands_in_the_bucket_the_server_keeps() {
        // 2026-10-09T13:45:17.250Z
        let t = 1_791_553_517_250;
        assert_eq!(bucket_start(t, "1S"), 1_791_553_517_000);
        assert_eq!(bucket_start(t, "5"), 1_791_553_500_000);
        // 2026-10-01T00:00:00Z, not 30-day buckets from the epoch.
        assert_eq!(bucket_start(t, "1M"), 1_790_812_800_000);
    }
}
