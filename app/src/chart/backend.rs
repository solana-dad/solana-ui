//! The chart's paint surface on GPUI: `dad_chart::canvas::Backend`'s five
//! primitives as quads, tessellated paths and shaped lines, in the chart
//! element's coordinates (the chart paints from its own top-left corner).
//!
//! A CSS family naming a monospace face paints in Geist Mono, any other in
//! Geist: the window's two faces, so the chart reads like the rest of it.
//!
//! The chart's CSS pixels are the design's: each is a [`px`] at the window's
//! zoom, and what is measured comes back divided by it.

use dad_chart::canvas::{Backend, Font, Path, Rect, Rgba, Stroke};
use gpui_kit::*;

use crate::assets;
use crate::zoom::{self, px};

pub struct GpuiBackend<'a> {
    pub window: &'a mut Window,
    pub cx: &'a mut App,
    /// The element's top-left corner in the window.
    pub origin: Point<Pixels>,
}

fn color(c: Rgba) -> Hsla {
    gpui_kit::Rgba { r: c.r, g: c.g, b: c.b, a: c.a }.into()
}

fn family(f: &Font) -> &'static str {
    let lower = f.family.to_ascii_lowercase();
    if lower.contains("mono") || lower.contains("courier") || lower.contains("consolas") {
        assets::MONO
    } else {
        assets::SANS
    }
}

fn gpui_font(f: &Font) -> gpui_kit::Font {
    gpui_kit::Font {
        family: family(f).into(),
        weight: FontWeight(f.weight as f32),
        style: if f.italic { FontStyle::Italic } else { FontStyle::Normal },
        ..font(family(f))
    }
}

impl GpuiBackend<'_> {
    fn bounds(&self, r: Rect) -> Bounds<Pixels> {
        Bounds::new(
            point(self.origin.x + px(r.x as f32), self.origin.y + px(r.y as f32)),
            size(px(r.w as f32), px(r.h as f32)),
        )
    }

    fn pt(&self, x: f64, y: f64) -> Point<Pixels> {
        point(self.origin.x + px(x as f32), self.origin.y + px(y as f32))
    }

    /// Paint within `clip` (intersected with the element's own mask).
    fn clipped(&mut self, clip: Option<Rect>, f: impl FnOnce(&mut Window, &mut App)) {
        match clip {
            Some(c) => {
                let mask = ContentMask { bounds: self.bounds(c) };
                let cx = &mut *self.cx;
                self.window.with_content_mask(Some(mask), |window| f(window, cx));
            }
            None => f(self.window, self.cx),
        }
    }

    fn shape(&mut self, text: &str, f: &Font, c: Rgba) -> ShapedLine {
        let run = TextRun {
            len: text.len(),
            font: gpui_font(f),
            color: color(c),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        self.window
            .text_system()
            .shape_line(text.to_string().into(), px(f.size as f32), &[run], None)
    }

    fn build(&self, path: &Path, mut builder: PathBuilder) -> Option<gpui_kit::Path<Pixels>> {
        for sub in &path.subpaths {
            let mut points = sub.points.iter();
            let Some(&(x, y)) = points.next() else { continue };
            builder.move_to(self.pt(x, y));
            for &(x, y) in points {
                builder.line_to(self.pt(x, y));
            }
            if sub.closed {
                builder.close();
            }
        }
        builder.build().ok()
    }
}

impl Backend for GpuiBackend<'_> {
    fn fill_rect(&mut self, rect: Rect, c: Rgba, clip: Option<Rect>) {
        let bounds = self.bounds(rect);
        self.clipped(clip, |window, _| window.paint_quad(fill(bounds, color(c))));
    }

    fn fill_path(&mut self, path: &Path, c: Rgba, clip: Option<Rect>) {
        let Some(p) = self.build(path, PathBuilder::fill()) else { return };
        self.clipped(clip, |window, _| window.paint_path(p, color(c)));
    }

    fn stroke_path(&mut self, path: &Path, stroke: &Stroke, c: Rgba, clip: Option<Rect>) {
        let mut builder = PathBuilder::stroke(px(stroke.width as f32));
        if !stroke.dash.is_empty() {
            let dash: Vec<Pixels> = stroke.dash.iter().map(|d| px(*d as f32)).collect();
            builder = builder.dash_array(&dash);
        }
        let Some(p) = self.build(path, builder) else { return };
        self.clipped(clip, |window, _| window.paint_path(p, color(c)));
    }

    fn fill_text(&mut self, text: &str, x: f64, y: f64, f: &Font, c: Rgba, clip: Option<Rect>) {
        let line = self.shape(text, f, c);
        // GPUI puts the baseline (line_height − ascent − descent) / 2 + ascent
        // under the origin: with the line exactly as tall as the face, the
        // canvas' baseline is `ascent` under it.
        let (ascent, descent) = (line.ascent, line.descent);
        let origin = point(self.origin.x + px(x as f32), self.origin.y + px(y as f32) - ascent);
        self.clipped(clip, |window, cx| {
            let _ = line.paint(origin, ascent + descent, gpui_kit::TextAlign::Left, None, window, cx);
        });
    }

    fn measure_text(&mut self, text: &str, f: &Font) -> f64 {
        if text.is_empty() {
            return 0.;
        }
        zoom::logical(self.shape(text, f, Rgba::TRANSPARENT).width) as f64
    }

    fn font_metrics(&mut self, f: &Font) -> (f64, f64) {
        let ts = self.window.text_system();
        let id = ts.resolve_font(&gpui_font(f));
        let size = px(f.size as f32);
        let ascent = zoom::logical(ts.ascent(id, size));
        let descent = zoom::logical(ts.descent(id, size));
        (ascent as f64, descent.abs() as f64)
    }

    fn device_pixel_ratio(&self) -> f64 {
        (self.window.scale_factor() * zoom::get()) as f64
    }
}
