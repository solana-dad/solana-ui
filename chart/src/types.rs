//! The TradingView-shaped types the widget's code reads (raze-charts
//! `src/types/tv/*.d.ts`): bars, marks, drawing points, the symbol, the
//! style and tool names. Only what the ported modules use; the datafeed and
//! widget API surfaces are not ported.

use serde::{Deserialize, Serialize};

/// A resolution as TradingView writes it: `"1S"`, `"1"`, `"60"`, `"1D"`,
/// `"1W"`, `"1M"` (see [`crate::util::resolution`]).
pub type ResolutionString = String;

/// An IANA zone id (`"Etc/UTC"`, `"Europe/Rome"`).
pub type Timezone = String;

/// One bar. `time` is milliseconds since the Unix epoch (UTC).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Bar {
    pub time: f64,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<f64>,
}

/// The four named mark colours, or a custom pair.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MarkColor {
    Const(MarkConstColor),
    Custom(MarkCustomColor),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MarkConstColor {
    Red,
    Green,
    Blue,
    Yellow,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MarkCustomColor {
    pub border: String,
    pub background: String,
}

/// A mark on a bar: a lettered circle above it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Mark {
    pub id: String,
    /// Unix time in SECONDS.
    pub time: f64,
    pub color: MarkColor,
    /// The tooltip.
    pub text: String,
    /// The letter in the circle.
    pub label: String,
    pub label_font_color: String,
    pub min_size: f64,
    #[serde(default)]
    pub border_width: Option<f64>,
    #[serde(default)]
    pub hovered_border_width: Option<f64>,
}

/// A badge on the time axis.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TimescaleMark {
    pub id: String,
    /// Unix time in SECONDS.
    pub time: f64,
    /// `red`, `green`, `blue`, `yellow` or a CSS colour.
    pub color: String,
    pub label: String,
    #[serde(default)]
    pub tooltip: Vec<String>,
}

/// A drawing's anchor: a time and, for every kind but the vertical line, a
/// price.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ShapePoint {
    /// Unix time in SECONDS.
    pub time: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price: Option<f64>,
}

/// What the chart knows of the symbol on screen.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LibrarySymbolInfo {
    pub name: String,
    #[serde(default)]
    pub ticker: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    /// TradingView session string; `"24x7"` for a market that never closes.
    pub session: String,
    pub timezone: Timezone,
    pub exchange: String,
    pub minmov: f64,
    pub pricescale: f64,
    #[serde(default)]
    pub has_intraday: Option<bool>,
    #[serde(default)]
    pub has_seconds: Option<bool>,
    #[serde(default)]
    pub has_daily: Option<bool>,
    #[serde(default)]
    pub has_weekly_and_monthly: Option<bool>,
    #[serde(default)]
    pub supported_resolutions: Option<Vec<ResolutionString>>,
    #[serde(default)]
    pub volume_precision: Option<u32>,
    /// `"price"` or `"volume"`.
    #[serde(default)]
    pub format: Option<String>,
}

impl Default for LibrarySymbolInfo {
    fn default() -> LibrarySymbolInfo {
        LibrarySymbolInfo {
            name: String::new(),
            ticker: None,
            description: None,
            session: "24x7".into(),
            timezone: "Etc/UTC".into(),
            exchange: String::new(),
            minmov: 1.,
            pricescale: 100.,
            has_intraday: Some(true),
            has_seconds: Some(true),
            has_daily: Some(true),
            has_weekly_and_monthly: Some(true),
            supported_resolutions: None,
            volume_precision: None,
            format: None,
        }
    }
}

macro_rules! names {
    ($(#[$m:meta])* $name:ident { $($v:ident = $s:literal),+ $(,)? }) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        pub enum $name {
            $(#[serde(rename = $s)] $v),+
        }

        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$v),+];

            /// The name as TradingView writes it.
            pub fn as_str(self) -> &'static str {
                match self {
                    $($name::$v => $s),+
                }
            }

            pub fn parse(s: &str) -> Option<$name> {
                match s {
                    $($s => Some($name::$v),)+
                    _ => None,
                }
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

names! {
    /// The main series' style.
    ChartStyleName {
        Candles = "candles",
        Line = "line",
        Area = "area",
        HeikinAshi = "heikin_ashi",
        Bars = "bars",
        HollowCandles = "hollow_candles",
        Baseline = "baseline",
        Columns = "columns",
    }
}

names! {
    /// Where the volume paints.
    VolumeMode {
        Overlay = "overlay",
        Pane = "pane",
        Hidden = "hidden",
    }
}

names! {
    /// The left toolbar's tools: the cursor, and every drawing kind.
    SidebarToolId {
        Cursor = "cursor",
        TrendLine = "trend_line",
        HorizontalLine = "horizontal_line",
        VerticalLine = "vertical_line",
        Ray = "ray",
        ExtendedLine = "extended_line",
        Measure = "measure",
        FibRetracement = "fib_retracement",
        Rectangle = "rectangle",
        Text = "text",
    }
}

names! {
    ThemeName {
        Light = "light",
        Dark = "dark",
    }
}

// The enums come out of `names!`, which has no `#[default]` slot.
#[allow(clippy::derivable_impls)]
impl Default for ChartStyleName {
    fn default() -> ChartStyleName {
        ChartStyleName::Candles
    }
}

#[allow(clippy::derivable_impls)]
impl Default for VolumeMode {
    fn default() -> VolumeMode {
        VolumeMode::Overlay
    }
}

#[allow(clippy::derivable_impls)]
impl Default for SidebarToolId {
    fn default() -> SidebarToolId {
        SidebarToolId::Cursor
    }
}
