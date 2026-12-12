//! Port of raze-charts `src/core/theme.ts`.
//!
//! Maps the subset of TradingView `overrides` keys that host apps commonly set onto
//! our internal ThemeColors. Unknown override keys are ignored (no-op), matching
//! TV's behaviour of silently accepting any override string.

use std::collections::HashMap;

use crate::core::context::{OverrideValue, ThemeColors};
use crate::drawings::tools::common::is_js_space;
use crate::types::ThemeName;
use crate::util::format::js_number_to_string;

fn dark_defaults() -> ThemeColors {
    ThemeColors {
        pane_background: "#131722".into(),
        vert_grid: "rgba(255,255,255,0.06)".into(),
        horz_grid: "rgba(255,255,255,0.06)".into(),
        crosshair: "rgba(255,255,255,0.3)".into(),
        scale_text: "#9598a1".into(),
        scale_background: "#131722".into(),
        scale_line: "#363a45".into(),
        candle_up: "#26a69a".into(),
        candle_down: "#ef5350".into(),
        border_up: "#26a69a".into(),
        border_down: "#ef5350".into(),
        wick_up: "#26a69a".into(),
        wick_down: "#ef5350".into(),
        vol_up: "rgba(38,166,154,0.5)".into(),
        vol_down: "rgba(239,83,80,0.5)".into(),
        line_color: None,
        drawing_default: None,
        handle_fill: None,
        handle_stroke: None,
        label_background: None,
        label_text: None,
        show_price_scale_crosshair_label: true,
        show_time_scale_crosshair_label: true,
    }
}

fn light_defaults() -> ThemeColors {
    ThemeColors {
        pane_background: "#ffffff".into(),
        vert_grid: "rgba(0,0,0,0.06)".into(),
        horz_grid: "rgba(0,0,0,0.06)".into(),
        crosshair: "rgba(0,0,0,0.3)".into(),
        scale_text: "#131722".into(),
        scale_background: "#ffffff".into(),
        scale_line: "#e0e3eb".into(),
        ..dark_defaults()
    }
}

/// The dark (default) or light theme with the widget `overrides` applied.
pub fn build_theme(theme: Option<ThemeName>, overrides: &HashMap<String, OverrideValue>) -> ThemeColors {
    let mut theme = if theme == Some(ThemeName::Light) { light_defaults() } else { dark_defaults() };
    let o = overrides;

    let s = |key: &str| -> Option<String> { o.get(key).and_then(|v| v.as_str()).map(str::to_string) };
    let b = |key: &str, fallback: bool| -> bool { o.get(key).and_then(|v| v.as_bool()).unwrap_or(fallback) };

    theme.pane_background = s("paneProperties.background").unwrap_or(theme.pane_background);
    theme.vert_grid = s("paneProperties.vertGridProperties.color").unwrap_or(theme.vert_grid);
    theme.horz_grid = s("paneProperties.horzGridProperties.color").unwrap_or(theme.horz_grid);
    theme.crosshair = s("paneProperties.crossHairProperties.color").unwrap_or(theme.crosshair);

    theme.scale_text = s("scalesProperties.textColor").unwrap_or(theme.scale_text);
    theme.scale_background = s("scalesProperties.backgroundColor").unwrap_or(theme.scale_background);
    theme.scale_line = s("scalesProperties.lineColor").unwrap_or(theme.scale_line);
    theme.show_price_scale_crosshair_label =
        b("scalesProperties.showPriceScaleCrosshairLabel", theme.show_price_scale_crosshair_label);
    theme.show_time_scale_crosshair_label =
        b("scalesProperties.showTimeScaleCrosshairLabel", theme.show_time_scale_crosshair_label);

    let cs = "mainSeriesProperties.candleStyle.";
    theme.candle_up = s(&format!("{cs}upColor")).unwrap_or(theme.candle_up);
    theme.candle_down = s(&format!("{cs}downColor")).unwrap_or(theme.candle_down);
    theme.border_up = s(&format!("{cs}borderUpColor")).unwrap_or(theme.border_up);
    theme.border_down = s(&format!("{cs}borderDownColor")).unwrap_or(theme.border_down);
    theme.wick_up = s(&format!("{cs}wickUpColor")).unwrap_or(theme.wick_up);
    theme.wick_down = s(&format!("{cs}wickDownColor")).unwrap_or(theme.wick_down);

    // Line/area series colour; falls back to candleUp at draw time when unset.
    theme.line_color = s("mainSeriesProperties.lineStyle.color")
        .or_else(|| s("mainSeriesProperties.areaStyle.linecolor"))
        .or(theme.line_color);

    // Volume colours derive from candle colours unless explicitly overridden.
    theme.vol_up = s("mainSeriesProperties.volumeStyle.upColor").unwrap_or_else(|| with_alpha(&theme.candle_up, 0.5));
    theme.vol_down =
        s("mainSeriesProperties.volumeStyle.downColor").unwrap_or_else(|| with_alpha(&theme.candle_down, 0.5));

    apply_drawing_tokens(&mut theme, &s);
    theme
}

/// Override keys for the drawing tokens. They are Raze-specific (TradingView
/// has no equivalent), so they live under their own `drawings.` prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DrawingThemeOverrides {
    pub drawing_default: &'static str,
    pub handle_fill: &'static str,
    pub handle_stroke: &'static str,
    pub label_background: &'static str,
    pub label_text: &'static str,
}

/// Override keys for the drawing tokens.
pub const DRAWING_THEME_OVERRIDES: DrawingThemeOverrides = DrawingThemeOverrides {
    drawing_default: "drawings.defaultColor",
    handle_fill: "drawings.handleFillColor",
    handle_stroke: "drawings.handleBorderColor",
    label_background: "drawings.labelBackgroundColor",
    label_text: "drawings.labelTextColor",
};

/// Dark and light label text colours; both keep >= 4.5:1 on their backdrop.
const LABEL_TEXT_ON_DARK: &str = "#d1d4dc";
const LABEL_TEXT_ON_LIGHT: &str = "#131722";

/// Fill the drawing tokens (seam: W1B-11). They derive from the pane so an
/// overridden background still gets readable handles and labels:
/// - `drawing_default`: one default colour for UI- and API-created drawings.
/// - `handle_fill`: the pane background, so handles read as hollow rings.
/// - `handle_stroke`: left unset unless overridden; painters then use the
///   drawing's own colour (the accent border).
/// - `label_background` / `label_text`: a near-opaque pane-coloured backdrop
///   with a text colour picked for >= 4.5:1 contrast against it.
fn apply_drawing_tokens(theme: &mut ThemeColors, s: &dyn Fn(&str) -> Option<String>) {
    theme.drawing_default =
        Some(s(DRAWING_THEME_OVERRIDES.drawing_default).unwrap_or_else(|| DEFAULT_DRAWING_COLOR.to_string()));
    theme.handle_fill = Some(s(DRAWING_THEME_OVERRIDES.handle_fill).unwrap_or_else(|| theme.pane_background.clone()));
    if let Some(handle_stroke) = s(DRAWING_THEME_OVERRIDES.handle_stroke) {
        theme.handle_stroke = Some(handle_stroke);
    }
    let label_background =
        s(DRAWING_THEME_OVERRIDES.label_background).unwrap_or_else(|| with_alpha(&theme.pane_background, 0.92));
    theme.label_text = Some(s(DRAWING_THEME_OVERRIDES.label_text).unwrap_or_else(|| {
        if is_light_color(&label_background) { LABEL_TEXT_ON_LIGHT } else { LABEL_TEXT_ON_DARK }.to_string()
    }));
    theme.label_background = Some(label_background);
}

/// Default drawing colour (TradingView's drawing blue), shared by UI and API drawings.
pub const DEFAULT_DRAWING_COLOR: &str = "#2962ff";

#[derive(Debug, Clone, Copy, PartialEq)]
struct Rgb {
    r: f64,
    g: f64,
    b: f64,
}

/// Parse a #rgb / #rrggbb colour into channels, or `None` for other formats.
fn parse_hex(color: &str) -> Option<Rgb> {
    let hex = color.trim_matches(is_js_space).strip_prefix('#')?;
    if !(hex.len() == 3 || hex.len() == 6) || !hex.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let h: String = if hex.len() == 3 { hex.chars().flat_map(|c| [c, c]).collect() } else { hex.to_string() };
    let channel = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).map(f64::from).ok();
    Some(Rgb { r: channel(0)?, g: channel(2)?, b: channel(4)? })
}

/// `rgb()` / `rgba()` with commas or spaces, percent channels and an optional alpha.
fn parse_rgb(color: &str) -> Option<Rgb> {
    let c = color.trim_matches(is_js_space);
    let lower = c.to_ascii_lowercase();
    let rest = lower.strip_prefix("rgba(").or_else(|| lower.strip_prefix("rgb("))?;
    let rest = rest.strip_suffix(')')?;
    let s: Vec<char> = rest.chars().collect();
    let mut i = 0;
    let skip_space = |i: &mut usize| -> usize {
        let start = *i;
        while *i < s.len() && is_js_space(s[*i]) {
            *i += 1;
        }
        *i - start
    };
    let number = |i: &mut usize| -> Option<String> {
        let start = *i;
        while *i < s.len() && (s[*i].is_ascii_digit() || s[*i] == '.') {
            *i += 1;
        }
        (*i > start).then(|| s[start..*i].iter().collect())
    };
    let percent = |i: &mut usize| -> bool {
        if *i < s.len() && s[*i] == '%' {
            *i += 1;
            true
        } else {
            false
        }
    };
    // `(?:\s*,\s*|\s+)`
    let separator = |i: &mut usize| -> bool {
        let start = *i;
        skip_space(i);
        if *i < s.len() && s[*i] == ',' {
            *i += 1;
            skip_space(i);
            true
        } else {
            *i > start
        }
    };
    skip_space(&mut i);
    let mut channels = [0.; 3];
    for (n, slot) in channels.iter_mut().enumerate() {
        if n > 0 && !separator(&mut i) {
            return None;
        }
        let raw = number(&mut i)?;
        let pct = percent(&mut i);
        // Number(raw): NaN for "1.2.3" or ".".
        let value = raw.parse::<f64>().unwrap_or(f64::NAN);
        *slot = if pct { value * 2.55 } else { value };
    }
    // `(?:\s*[,/]\s*[\d.]+%?)?`
    let before_alpha = i;
    skip_space(&mut i);
    if i < s.len() && (s[i] == ',' || s[i] == '/') {
        i += 1;
        skip_space(&mut i);
        if number(&mut i).is_some() {
            percent(&mut i);
        } else {
            i = before_alpha;
        }
    } else {
        i = before_alpha;
    }
    skip_space(&mut i);
    if i != s.len() {
        return None;
    }
    let [r, g, b] = channels;
    if ![r, g, b].iter().all(|v| v.is_finite()) {
        return None;
    }
    Some(Rgb { r, g, b })
}

/// Convert a #rrggbb / #rgb colour to an rgba() string with the given alpha.
pub fn with_alpha(color: &str, alpha: f64) -> String {
    match parse_hex(color) {
        Some(c) => format!("rgba({},{},{},{})", c.r, c.g, c.b, js_number_to_string(alpha)),
        // Already rgba/named — return as-is.
        None => color.trim_matches(is_js_space).to_string(),
    }
}

/// True when a hex, rgb, or common named colour reads as a light background.
pub fn is_light_color(color: &str) -> bool {
    let named = |name: &str| -> Option<Rgb> {
        let (r, g, b) = match name {
            "white" => (255., 255., 255.),
            "black" => (0., 0., 0.),
            "ivory" => (255., 255., 240.),
            "snow" => (255., 250., 250.),
            _ => return None,
        };
        Some(Rgb { r, g, b })
    };
    let Some(c) = parse_hex(color)
        .or_else(|| parse_rgb(color))
        .or_else(|| named(&color.trim_matches(is_js_space).to_lowercase()))
    else {
        return false;
    };
    // Rec. 601 luma — good enough to pick a contrasting pill colour.
    0.299 * c.r + 0.587 * c.g + 0.114 * c.b > 160.
}

#[cfg(test)]
mod tests {
    use super::*;

    fn overrides(pairs: &[(&str, &str)]) -> HashMap<String, OverrideValue> {
        pairs.iter().map(|(k, v)| (k.to_string(), OverrideValue::Text(v.to_string()))).collect()
    }

    /// WCAG relative luminance of `#rrggbb` or `rgb(a)(…)`, as tests/drawing-tools.mjs computes it.
    fn luminance(color: &str) -> f64 {
        let rgb: Vec<f64> = match parse_hex(color) {
            Some(c) if color.len() == 7 => vec![c.r, c.g, c.b],
            _ => {
                let inner = color.split_once('(').unwrap().1.trim_end_matches(')');
                inner.split(',').take(3).map(|v| v.trim().parse().unwrap()).collect()
            }
        };
        let lin: Vec<f64> = rgb
            .iter()
            .map(|c| {
                let s = c / 255.;
                if s <= 0.03928 {
                    s / 12.92
                } else {
                    ((s + 0.055) / 1.055).powf(2.4)
                }
            })
            .collect();
        0.2126 * lin[0] + 0.7152 * lin[1] + 0.0722 * lin[2]
    }

    fn contrast(a: &str, b: &str) -> f64 {
        let (x, y) = (luminance(a), luminance(b));
        let (hi, lo) = if x > y { (x, y) } else { (y, x) };
        (hi + 0.05) / (lo + 0.05)
    }

    // tests/drawing-tools.mjs, "Theme tokens and contrast".
    #[test]
    fn drawing_tokens_derive_from_the_pane_and_keep_contrast() {
        for theme in [ThemeName::Dark, ThemeName::Light] {
            let tokens = build_theme(Some(theme), &HashMap::new());
            assert_eq!(tokens.drawing_default.as_deref(), Some(DEFAULT_DRAWING_COLOR), "{theme}: one default colour token");
            assert_eq!(tokens.handle_fill.as_deref(), Some(tokens.pane_background.as_str()), "{theme}: handles are filled with the pane background");
            let ratio = contrast(tokens.label_text.as_deref().unwrap(), &tokens.pane_background);
            assert!(ratio >= 4.5, "{theme}: label text keeps >= 4.5:1 on the label backdrop ({ratio:.2}:1)");
        }
        let custom = build_theme(
            Some(ThemeName::Light),
            &overrides(&[
                ("drawings.defaultColor", "#ff00aa"),
                ("drawings.handleFillColor", "#eeeeee"),
                ("drawings.handleBorderColor", "#111111"),
                ("drawings.labelBackgroundColor", "#000000"),
                ("drawings.labelTextColor", "#fefefe"),
            ]),
        );
        assert_eq!(custom.drawing_default.as_deref(), Some("#ff00aa"));
        assert_eq!(custom.handle_fill.as_deref(), Some("#eeeeee"));
        assert_eq!(custom.handle_stroke.as_deref(), Some("#111111"));
        assert_eq!(custom.label_background.as_deref(), Some("#000000"));
        assert_eq!(custom.label_text.as_deref(), Some("#fefefe"), "every drawing token can be overridden");
        let light_backdrop = build_theme(None, &overrides(&[("drawings.labelBackgroundColor", "#ffffff")]));
        assert_eq!(light_backdrop.label_text.as_deref(), Some("#131722"), "an overridden light label backdrop gets dark label text");
    }

    #[test]
    fn colours_parse_like_the_typescript() {
        assert_eq!(with_alpha("#26a69a", 0.5), "rgba(38,166,154,0.5)");
        assert_eq!(with_alpha("#fff", 0.92), "rgba(255,255,255,0.92)");
        assert_eq!(with_alpha(" rgba(1,2,3,0.4) ", 0.5), "rgba(1,2,3,0.4)", "non-hex colours pass through trimmed");
        assert!(is_light_color("#ffffff") && is_light_color("white") && is_light_color("Snow"));
        assert!(!is_light_color("#131722") && !is_light_color("black") && !is_light_color("nonsense"));
        assert!(is_light_color("rgb(250, 250, 250)") && is_light_color("rgba(100% 100% 100% / 50%)"));
        assert!(!is_light_color("rgb(1.2.3, 0, 0)"), "a malformed channel is not a colour");
        let dark = build_theme(None, &HashMap::new());
        assert_eq!(dark.vol_up, "rgba(38,166,154,0.5)");
        assert_eq!(dark.label_background.as_deref(), Some("rgba(19,23,34,0.92)"));
        assert_eq!(dark.label_text.as_deref(), Some("#d1d4dc"));
        assert_eq!(dark.handle_stroke, None, "the handle border follows the drawing unless overridden");
    }

    #[test]
    fn overrides_reach_the_series_colours() {
        let mut o = overrides(&[("mainSeriesProperties.candleStyle.upColor", "#00ff00")]);
        o.insert("scalesProperties.showPriceScaleCrosshairLabel".into(), OverrideValue::Bool(false));
        o.insert("mainSeriesProperties.areaStyle.linecolor".into(), OverrideValue::Text("#abcdef".into()));
        let t = build_theme(Some(ThemeName::Dark), &o);
        assert_eq!(t.candle_up, "#00ff00");
        assert_eq!(t.vol_up, "rgba(0,255,0,0.5)", "volume follows the candle colour");
        assert!(!t.show_price_scale_crosshair_label && t.show_time_scale_crosshair_label);
        assert_eq!(t.line_color.as_deref(), Some("#abcdef"));
    }
}
