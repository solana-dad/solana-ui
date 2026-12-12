//! Port of raze-charts `src/engine/paint/pixel.ts`.
//!
//! Bitmap-space painting helpers (AD-04).
//!
//! The engine paints in CSS pixels scaled by the device pixel ratio, so a
//! CSS-space line at `Math.round(x) + 0.5` with `lineWidth = 1` is only crisp
//! at integer DPR. At 125 %, 150 % or 175 % scaling it lands between device
//! pixels and becomes a two-pixel half-intensity smear. These helpers convert
//! CSS geometry to whole device pixels instead: every edge is rounded in
//! device space and every hairline is `max(1, floor(cssWidth × ratio))` device
//! pixels thick, so an axis-aligned line or rectangle is a run of
//! full-intensity pixels at any DPR.
//!
//! Conventions
//! - A line "at CSS coordinate c" starts at device pixel `round(c × ratio)` and
//!   grows by `floor((width - 1) / 2)` pixels to the left/up, so odd widths are
//!   centred on that pixel. At DPR 1 this is the classic `Math.round(c) + 0.5`.
//! - Rectangles round each edge independently, so rectangles that share a CSS
//!   edge tile without gaps or overlaps.
//! - The ratio is the canvas' [`Canvas::device_pixel_ratio`], which is what the
//!   host paints the frame with. A canvas that reports none (a test double)
//!   falls back to the view's DPR.
//!
//! The TypeScript switched the context to an identity transform and painted
//! device pixels. [`Canvas`] has no transforms: a [`BitmapSpace`] takes device
//! coordinates and hands the canvas the same values divided by the ratio,
//! which the host multiplies back onto the same whole device pixels.
//!
//! This module has no engine imports so a renderer without the financial
//! widget can adopt it.

use crate::canvas::Canvas;
use crate::util::format::js_round;

/// A rectangle in whole device pixels.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct DeviceRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// A paint scope in device pixels.
pub struct BitmapSpace<'c, 'a> {
    pub ctx: &'c mut Canvas<'a>,
    /// Device pixels per CSS pixel along x.
    pub hpr: f64,
    /// Device pixels per CSS pixel along y.
    pub vpr: f64,
    ox: f64,
    oy: f64,
}

impl std::fmt::Debug for BitmapSpace<'_, '_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BitmapSpace").field("hpr", &self.hpr).field("vpr", &self.vpr).finish_non_exhaustive()
    }
}

/// Integer device thickness of a `css_width` line: at least one device pixel.
pub fn device_line_width(css_width: f64, ratio: f64) -> f64 {
    (css_width * ratio).floor().max(1.)
}

/// First device pixel of a `width`-pixel line whose anchor pixel is `anchor`.
pub fn line_start(anchor: f64, width: f64) -> f64 {
    anchor - ((width - 1.) / 2.).floor()
}

impl<'c, 'a> BitmapSpace<'c, 'a> {
    /// Device column of a CSS x coordinate (edge-aligned, integer).
    pub fn x(&self, css_x: f64) -> f64 {
        js_round(css_x * self.hpr + self.ox)
    }

    /// Device row of a CSS y coordinate (edge-aligned, integer).
    pub fn y(&self, css_y: f64) -> f64 {
        js_round(css_y * self.vpr + self.oy)
    }

    /// Integer device thickness of a vertical line `css_width` CSS pixels wide.
    pub fn line_w(&self, css_width: f64) -> f64 {
        device_line_width(css_width, self.hpr)
    }

    /// Integer device thickness of a horizontal line `css_width` CSS pixels tall.
    pub fn line_h(&self, css_width: f64) -> f64 {
        device_line_width(css_width, self.vpr)
    }

    // ── The canvas calls, in device pixels ─────────────────────────────────

    /// The CSS x of a device column.
    pub fn css_x(&self, device_x: f64) -> f64 {
        (device_x - self.ox) / self.hpr
    }

    /// The CSS y of a device row.
    pub fn css_y(&self, device_y: f64) -> f64 {
        (device_y - self.oy) / self.vpr
    }

    /// `fillRect` in device pixels.
    pub fn fill_rect(&mut self, x: f64, y: f64, w: f64, h: f64) {
        let (cx, cy) = (self.css_x(x), self.css_y(y));
        self.ctx.fill_rect(cx, cy, w / self.hpr, h / self.vpr);
    }

    /// `strokeRect` in device pixels.
    pub fn stroke_rect(&mut self, x: f64, y: f64, w: f64, h: f64) {
        let (cx, cy) = (self.css_x(x), self.css_y(y));
        self.ctx.stroke_rect(cx, cy, w / self.hpr, h / self.vpr);
    }

    /// `rect` in device pixels.
    pub fn rect(&mut self, x: f64, y: f64, w: f64, h: f64) {
        let (cx, cy) = (self.css_x(x), self.css_y(y));
        self.ctx.rect(cx, cy, w / self.hpr, h / self.vpr);
    }

    /// `moveTo` in device pixels.
    pub fn move_to(&mut self, x: f64, y: f64) {
        let (cx, cy) = (self.css_x(x), self.css_y(y));
        self.ctx.move_to(cx, cy);
    }

    /// `lineTo` in device pixels.
    pub fn line_to(&mut self, x: f64, y: f64) {
        let (cx, cy) = (self.css_x(x), self.css_y(y));
        self.ctx.line_to(cx, cy);
    }

    /// `arc` in device pixels (the radius along x).
    pub fn arc(&mut self, x: f64, y: f64, radius: f64, start: f64, end: f64, counterclockwise: bool) {
        let (cx, cy) = (self.css_x(x), self.css_y(y));
        self.ctx.arc(cx, cy, radius / self.hpr, start, end, counterclockwise);
    }

    /// `lineWidth = width` in device pixels.
    pub fn set_line_width(&mut self, width: f64) {
        self.ctx.set_line_width(width / self.hpr);
    }

    /// `setLineDash` in device pixels.
    pub fn set_line_dash(&mut self, segments: &[f64]) {
        let css: Vec<f64> = segments.iter().map(|s| s / self.hpr).collect();
        self.ctx.set_line_dash(&css);
    }
}

/// Run `draw` with a device-pixel scope over `ctx`. The canvas state (clip,
/// styles) is saved before and restored afterwards, whatever `draw` does.
///
/// `fallback_ratio` is used when the canvas reports no pixel ratio (test
/// doubles); pass the view's `dpr`.
pub fn with_bitmap_space<T>(ctx: &mut Canvas<'_>, fallback_ratio: f64, draw: impl FnOnce(&mut BitmapSpace<'_, '_>) -> T) -> T {
    let ratio = ctx.device_pixel_ratio();
    let ratio = if ratio.is_finite() && ratio > 0. {
        ratio
    } else if fallback_ratio.is_finite() && fallback_ratio > 0. {
        fallback_ratio
    } else {
        1.
    };
    ctx.save();
    let out = {
        let mut space = BitmapSpace { ctx: &mut *ctx, hpr: ratio, vpr: ratio, ox: 0., oy: 0. };
        draw(&mut space)
    };
    ctx.restore();
    out
}

/// Snap a CSS rectangle to device pixels, rounding each edge independently.
pub fn snap_rect(s: &BitmapSpace<'_, '_>, x: f64, y: f64, w: f64, h: f64) -> DeviceRect {
    let x0 = s.x(x.min(x + w));
    let x1 = s.x(x.max(x + w));
    let y0 = s.y(y.min(y + h));
    let y1 = s.y(y.max(y + h));
    DeviceRect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 }
}

/// Device rectangle of a vertical line at CSS `x` from `y1` to `y2`.
pub fn v_line_rect(s: &BitmapSpace<'_, '_>, x: f64, y1: f64, y2: f64, css_width: f64) -> DeviceRect {
    let w = s.line_w(css_width);
    let top = s.y(y1.min(y2));
    let bottom = s.y(y1.max(y2));
    DeviceRect { x: line_start(s.x(x), w), y: top, w, h: (bottom - top).max(0.) }
}

/// Device rectangle of a horizontal line at CSS `y` from `x1` to `x2`.
pub fn h_line_rect(s: &BitmapSpace<'_, '_>, y: f64, x1: f64, x2: f64, css_width: f64) -> DeviceRect {
    let h = s.line_h(css_width);
    let left = s.x(x1.min(x2));
    let right = s.x(x1.max(x2));
    DeviceRect { x: left, y: line_start(s.y(y), h), w: (right - left).max(0.), h }
}

/// Fill a device rectangle with the current fill style (skips empty ones).
pub fn fill_device_rect(s: &mut BitmapSpace<'_, '_>, r: DeviceRect) {
    if r.w > 0. && r.h > 0. {
        s.fill_rect(r.x, r.y, r.w, r.h);
    }
}

/// Append a device rectangle to the current path (batch several, then fill once).
pub fn path_device_rect(s: &mut BitmapSpace<'_, '_>, r: DeviceRect) {
    if r.w > 0. && r.h > 0. {
        s.rect(r.x, r.y, r.w, r.h);
    }
}

/// Fill a crisp vertical line with the current fill style.
pub fn crisp_v_line(s: &mut BitmapSpace<'_, '_>, x: f64, y1: f64, y2: f64, css_width: f64) {
    let r = v_line_rect(s, x, y1, y2, css_width);
    fill_device_rect(s, r);
}

/// Fill a crisp horizontal line with the current fill style.
pub fn crisp_h_line(s: &mut BitmapSpace<'_, '_>, y: f64, x1: f64, x2: f64, css_width: f64) {
    let r = h_line_rect(s, y, x1, x2, css_width);
    fill_device_rect(s, r);
}

/// Fill a crisp, optionally dashed, horizontal line with the current fill
/// style. `dash` alternates on/off lengths in CSS pixels, scaled to whole
/// device pixels; dashes are filled rectangles because canvas stroke dashing
/// anti-aliases dash ends at fractional DPRs.
pub fn dashed_h_line(s: &mut BitmapSpace<'_, '_>, y: f64, x1: f64, x2: f64, css_width: f64, dash: &[f64]) {
    let r = h_line_rect(s, y, x1, x2, css_width);
    if r.w <= 0. || r.h <= 0. {
        return;
    }
    let mut pattern: Vec<f64> = dash.iter().map(|part| js_round(part * s.hpr).max(1.)).collect();
    if pattern.is_empty() {
        s.fill_rect(r.x, r.y, r.w, r.h);
        return;
    }
    // An odd-length pattern repeats twice per period, like setLineDash().
    if pattern.len() % 2 == 1 {
        pattern.extend_from_within(..);
    }
    let end = r.x + r.w;
    s.ctx.begin_path();
    let mut x = r.x;
    let mut k = 0;
    while x < end {
        if k % 2 == 0 {
            s.rect(x, r.y, pattern[k].min(end - x), r.h);
        }
        x += pattern[k];
        k = (k + 1) % pattern.len();
    }
    s.ctx.fill();
}

/// Stroke the inside border of a CSS rectangle as crisp device-pixel bands.
pub fn stroke_rect_inside(s: &mut BitmapSpace<'_, '_>, x: f64, y: f64, w: f64, h: f64, css_width: f64) {
    let r = snap_rect(s, x, y, w, h);
    let (bw, bh) = (s.line_w(css_width), s.line_h(css_width));
    fill_rect_border(s, r, bw, bh);
}

/// Fill the `bw` × `bh` inside border of a device rectangle.
pub fn fill_rect_border(s: &mut BitmapSpace<'_, '_>, r: DeviceRect, bw: f64, bh: f64) {
    if r.w <= 0. || r.h <= 0. {
        return;
    }
    if r.w <= bw * 2. || r.h <= bh * 2. {
        s.fill_rect(r.x, r.y, r.w, r.h);
        return;
    }
    s.ctx.begin_path();
    s.rect(r.x, r.y, r.w, bh);
    s.rect(r.x, r.y + r.h - bh, r.w, bh);
    s.rect(r.x, r.y + bh, bw, r.h - bh * 2.);
    s.rect(r.x + r.w - bw, r.y + bh, bw, r.h - bh * 2.);
    s.ctx.fill();
}

/// Clip to a CSS rectangle snapped to device pixels.
pub fn clip_to_rect(s: &mut BitmapSpace<'_, '_>, x: f64, y: f64, w: f64, h: f64) -> DeviceRect {
    let r = snap_rect(s, x, y, w, h);
    s.ctx.begin_path();
    s.rect(r.x, r.y, r.w, r.h);
    s.ctx.clip();
    r
}

/// Device pixels per CSS pixel along each axis.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PixelRatio {
    pub h: f64,
    pub v: f64,
}

/// Device pixels per CSS pixel of the canvas (the value a CSS-space painter
/// needs to land on whole device pixels), or `fallback`.
pub fn context_pixel_ratio(ctx: &Canvas<'_>, fallback: f64) -> PixelRatio {
    let ratio = ctx.device_pixel_ratio();
    if ratio.is_finite() && ratio > 0. {
        return PixelRatio { h: ratio, v: ratio };
    }
    let ratio = if fallback.is_finite() && fallback > 0. { fallback } else { 1. };
    PixelRatio { h: ratio, v: ratio }
}

/// Round a CSS coordinate to the nearest device-pixel boundary while staying in
/// CSS space. Use it for shapes that must stay in CSS space (text, rounded
/// pills) but whose straight edges should still be crisp.
pub fn align_to_device(value: f64, ratio: f64) -> f64 {
    js_round(value * ratio) / ratio
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canvas::{Op, Recording};

    fn recording(dpr: f64) -> Recording {
        Recording { dpr, ..Recording::new() }
    }

    // tests/pixel-geometry.mjs, "pixel.ts".
    #[test]
    fn hairlines_are_whole_device_pixels() {
        for (dpr, expected) in [(1., 1.), (1.25, 1.), (1.5, 1.), (1.75, 1.), (2., 2.), (2.5, 2.), (3., 3.)] {
            assert_eq!(device_line_width(1., dpr), expected, "a 1px hairline is {expected} device px at DPR {dpr}");
        }
        assert_eq!(line_start(10., 1.), 10., "a one-pixel line starts at its anchor");
        assert_eq!(line_start(10., 3.), 9., "an odd line is centred on its anchor");
        assert_eq!(line_start(10., 2.), 10., "an even line grows right/down from its anchor");
    }

    #[test]
    fn the_scope_reads_the_canvas_ratio_and_restores_the_state() {
        let mut rec = recording(1.5);
        let mut ctx = Canvas::new(&mut rec);
        ctx.set_fill_style("#123456");
        with_bitmap_space(&mut ctx, 99., |s| {
            assert_eq!((s.hpr, s.vpr), (1.5, 1.5), "the bitmap scope reads its ratios from the canvas, not the fallback");
            assert_eq!((s.x(10.3), s.y(0.2)), (15., 0.), "CSS coordinates round to whole device pixels");
            let a = snap_rect(s, 0., 0., 10.3, 5.);
            let b = snap_rect(s, 10.3, 0., 7.1, 5.);
            assert_eq!(a.x + a.w, b.x, "rectangles that share a CSS edge tile without a gap or overlap");
            assert_eq!(v_line_rect(s, 7.7, 1., 9., 1.), DeviceRect { x: 12., y: 2., w: 1., h: 12. }, "a vertical hairline is one integer device column");
            assert_eq!(h_line_rect(s, 7.7, 1., 9., 2.), DeviceRect { x: 2., y: 11., w: 12., h: 3. }, "a 2px CSS line at DPR 1.5 is floor(3) device rows");
            s.ctx.set_fill_style("#ff0000");
        });
        assert_eq!(ctx.fill_style(), "#123456", "with_bitmap_space restores the canvas state");

        let mut rec = Recording::default();
        let mut ctx = Canvas::new(&mut rec);
        with_bitmap_space(&mut ctx, 2., |s| assert_eq!((s.hpr, s.vpr), (2., 2.), "a canvas without a ratio falls back to the view DPR"));
        with_bitmap_space(&mut ctx, f64::NAN, |s| assert_eq!(s.hpr, 1., "and to CSS pixels without either"));
    }

    #[test]
    fn dashes_are_whole_device_pixel_rectangles() {
        let mut rec = recording(1.5);
        {
            let mut ctx = Canvas::new(&mut rec);
            with_bitmap_space(&mut ctx, 1.5, |s| dashed_h_line(s, 10., 0., 20., 1., &[3., 3.]));
        }
        assert!(!rec.ops.iter().any(|op| matches!(op, Op::StrokePath { .. })), "dashes are filled, not stroked (stroked dash ends anti-alias)");
        let Some(Op::FillPath { path, .. }) = rec.ops.first() else { panic!("one filled path") };
        // 3 CSS px at DPR 1.5 = 4.5 -> 5 device px on, 5 off, across 30 device px.
        let dashes: Vec<(f64, f64)> = path
            .subpaths
            .iter()
            .map(|sub| (sub.points[0].0 * 1.5, (sub.points[1].0 - sub.points[0].0) * 1.5))
            .collect();
        let want = [(0., 5.), (10., 5.), (20., 5.)];
        assert_eq!(dashes.len(), want.len());
        for ((x, w), (wx, ww)) in dashes.iter().zip(want) {
            assert!((x - wx).abs() < 1e-9 && (w - ww).abs() < 1e-9, "dashes on a device-pixel period ({dashes:?})");
        }
        assert_eq!(align_to_device(10.6, 1.5), 16. / 1.5, "align_to_device snaps CSS values to device boundaries");
    }

    #[test]
    fn device_rectangles_land_on_device_pixels() {
        let mut rec = recording(1.25);
        {
            let mut ctx = Canvas::new(&mut rec);
            with_bitmap_space(&mut ctx, 1., |s| {
                crisp_v_line(s, 10.3, 0., 8., 1.);
                stroke_rect_inside(s, 0., 0., 20., 20., 1.);
            });
        }
        let Op::FillRect { rect, .. } = &rec.ops[0] else { panic!("the hairline is a filled rectangle") };
        assert_eq!(((rect.x * 1.25).round(), (rect.w * 1.25).round(), (rect.h * 1.25).round()), (13., 1., 10.));
        let Op::FillPath { path, .. } = &rec.ops[1] else { panic!("the border is one path") };
        assert_eq!(path.subpaths.len(), 4, "four bands");
    }
}
