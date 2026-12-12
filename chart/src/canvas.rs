//! **The paint surface**: the subset of the Canvas 2D API raze-charts'
//! painters use, with the same names in snake_case, so a painter ports line
//! by line (`ctx.fillRect(x, y, w, h)` is `ctx.fill_rect(x, y, w, h)`,
//! `ctx.fillStyle = c` is `ctx.set_fill_style(c)`).
//!
//! [`Canvas`] keeps the Canvas 2D semantics in one place: the state stack
//! (`save`/`restore`), CSS colours and `globalAlpha`, the current path (arcs
//! flattened to segments), rectangular clips, text alignment and baseline,
//! line dashes. A host paints through a [`Backend`] of five primitives, in
//! CSS pixels: a filled rectangle, a filled path, a stroked path, a line of
//! text and its width.
//!
//! What a painter cannot do here, because no ported painter needs it:
//! transforms (the engine's device-pixel transform is the host's; snap to
//! device pixels with [`Canvas::device_pixel_ratio`]), images, gradients.
//! `clip()` clips to the bounds of the current path: every clip in the
//! widget is a rectangle.

use std::f64::consts::PI;

/// An sRGB colour with alpha, each channel in 0..=1.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rgba {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Rgba {
    pub const TRANSPARENT: Rgba = Rgba { r: 0., g: 0., b: 0., a: 0. };

    pub fn with_alpha(self, a: f32) -> Rgba {
        Rgba { a, ..self }
    }

    /// `#rrggbb`, or `#rrggbbaa` when not opaque.
    pub fn to_hex(self) -> String {
        let c = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
        if self.a >= 1. {
            format!("#{:02x}{:02x}{:02x}", c(self.r), c(self.g), c(self.b))
        } else {
            format!("#{:02x}{:02x}{:02x}{:02x}", c(self.r), c(self.g), c(self.b), c(self.a))
        }
    }
}

/// A CSS colour as the canvas reads `fillStyle`: `#rgb`, `#rgba`, `#rrggbb`,
/// `#rrggbbaa`, `rgb()`/`rgba()` (commas or spaces, `/ alpha`, percent
/// alpha), `hsl()`/`hsla()`, `transparent` and the common named colours.
/// `None` for anything else (the canvas then keeps its previous style).
pub fn parse_color(s: &str) -> Option<Rgba> {
    let s = s.trim();
    let lower = s.to_ascii_lowercase();
    if let Some(hex) = lower.strip_prefix('#') {
        let digit = |i: usize, n: usize| u8::from_str_radix(&hex[i..i + n], 16).ok();
        let (r, g, b, a) = match hex.len() {
            3 | 4 => {
                let one = |i: usize| digit(i, 1).map(|v| v * 17);
                (one(0)?, one(1)?, one(2)?, if hex.len() == 4 { one(3)? } else { 255 })
            }
            6 | 8 => (
                digit(0, 2)?,
                digit(2, 2)?,
                digit(4, 2)?,
                if hex.len() == 8 { digit(6, 2)? } else { 255 },
            ),
            _ => return None,
        };
        return Some(Rgba {
            r: r as f32 / 255.,
            g: g as f32 / 255.,
            b: b as f32 / 255.,
            a: a as f32 / 255.,
        });
    }
    if let Some(args) = lower.strip_prefix("rgba(").or_else(|| lower.strip_prefix("rgb(")) {
        let v = css_args(args)?;
        if v.len() < 3 {
            return None;
        }
        let channel = |t: &str| -> Option<f32> {
            Some(match t.strip_suffix('%') {
                Some(p) => p.parse::<f32>().ok()? / 100.,
                None => t.parse::<f32>().ok()? / 255.,
            })
        };
        return Some(Rgba {
            r: channel(&v[0])?.clamp(0., 1.),
            g: channel(&v[1])?.clamp(0., 1.),
            b: channel(&v[2])?.clamp(0., 1.),
            a: v.get(3).map_or(Some(1.), |t| alpha(t))?.clamp(0., 1.),
        });
    }
    if let Some(args) = lower.strip_prefix("hsla(").or_else(|| lower.strip_prefix("hsl(")) {
        let v = css_args(args)?;
        if v.len() < 3 {
            return None;
        }
        let h = v[0].trim_end_matches("deg").parse::<f32>().ok()?;
        let pct = |t: &str| t.trim_end_matches('%').parse::<f32>().ok().map(|p| p / 100.);
        let (s, l) = (pct(&v[1])?, pct(&v[2])?);
        let (r, g, b) = hsl_to_rgb(h, s.clamp(0., 1.), l.clamp(0., 1.));
        return Some(Rgba {
            r,
            g,
            b,
            a: v.get(3).map_or(Some(1.), |t| alpha(t))?.clamp(0., 1.),
        });
    }
    let named = match lower.as_str() {
        "transparent" => return Some(Rgba::TRANSPARENT),
        "black" => 0x000000,
        "white" => 0xffffff,
        "red" => 0xff0000,
        "green" => 0x008000,
        "lime" => 0x00ff00,
        "blue" => 0x0000ff,
        "yellow" => 0xffff00,
        "orange" => 0xffa500,
        "purple" => 0x800080,
        "gray" | "grey" => 0x808080,
        "silver" => 0xc0c0c0,
        "cyan" | "aqua" => 0x00ffff,
        "magenta" | "fuchsia" => 0xff00ff,
        _ => return None,
    };
    Some(Rgba {
        r: ((named >> 16) & 0xff) as f32 / 255.,
        g: ((named >> 8) & 0xff) as f32 / 255.,
        b: (named & 0xff) as f32 / 255.,
        a: 1.,
    })
}

/// The arguments of `rgb(…)` / `hsl(…)`: commas, spaces, or `a b c / d`.
fn css_args(args: &str) -> Option<Vec<String>> {
    let inner = args.strip_suffix(')')?;
    let parts: Vec<String> = inner
        .replace('/', " ")
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect();
    Some(parts)
}

fn alpha(t: &str) -> Option<f32> {
    match t.strip_suffix('%') {
        Some(p) => Some(p.parse::<f32>().ok()? / 100.),
        None => t.parse::<f32>().ok(),
    }
}

fn hsl_to_rgb(h: f32, s: f32, l: f32) -> (f32, f32, f32) {
    let h = h.rem_euclid(360.) / 360.;
    if s == 0. {
        return (l, l, l);
    }
    let q = if l < 0.5 { l * (1. + s) } else { l + s - l * s };
    let p = 2. * l - q;
    let f = |mut t: f32| {
        if t < 0. {
            t += 1.;
        }
        if t > 1. {
            t -= 1.;
        }
        if t < 1. / 6. {
            p + (q - p) * 6. * t
        } else if t < 0.5 {
            q
        } else if t < 2. / 3. {
            p + (q - p) * (2. / 3. - t) * 6.
        } else {
            p
        }
    };
    (f(h + 1. / 3.), f(h), f(h - 1. / 3.))
}

/// An axis-aligned rectangle in CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub fn new(x: f64, y: f64, w: f64, h: f64) -> Rect {
        // A negative width or height spans the other way, as in fillRect.
        let (x, w) = if w < 0. { (x + w, -w) } else { (x, w) };
        let (y, h) = if h < 0. { (y + h, -h) } else { (y, h) };
        Rect { x, y, w, h }
    }

    pub fn right(&self) -> f64 {
        self.x + self.w
    }

    pub fn bottom(&self) -> f64 {
        self.y + self.h
    }

    pub fn intersect(&self, o: &Rect) -> Rect {
        let x = self.x.max(o.x);
        let y = self.y.max(o.y);
        let r = self.right().min(o.right());
        let b = self.bottom().min(o.bottom());
        Rect { x, y, w: (r - x).max(0.), h: (b - y).max(0.) }
    }
}

/// One subpath: its points in order, and whether it closes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SubPath {
    pub points: Vec<(f64, f64)>,
    pub closed: bool,
}

/// A path as `fill()` and `stroke()` hand it to the backend: subpaths of
/// straight segments (arcs already flattened).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Path {
    pub subpaths: Vec<SubPath>,
}

impl Path {
    fn current(&mut self) -> &mut SubPath {
        if self.subpaths.is_empty() {
            self.subpaths.push(SubPath::default());
        }
        self.subpaths.last_mut().expect("pushed above")
    }

    fn last_point(&self) -> Option<(f64, f64)> {
        self.subpaths.last().and_then(|s| s.points.last().copied())
    }

    /// The bounds of every point, or `None` for an empty path.
    pub fn bounds(&self) -> Option<Rect> {
        let mut it = self.subpaths.iter().flat_map(|s| s.points.iter());
        let &(x0, y0) = it.next()?;
        let (mut l, mut t, mut r, mut b) = (x0, y0, x0, y0);
        for &(x, y) in it {
            l = l.min(x);
            t = t.min(y);
            r = r.max(x);
            b = b.max(y);
        }
        Some(Rect { x: l, y: t, w: r - l, h: b - t })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextAlign {
    Left,
    Right,
    Center,
    #[default]
    Start,
    End,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextBaseline {
    Top,
    Hanging,
    Middle,
    #[default]
    Alphabetic,
    Ideographic,
    Bottom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LineCap {
    #[default]
    Butt,
    Round,
    Square,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LineJoin {
    #[default]
    Miter,
    Round,
    Bevel,
}

/// A CSS font as the canvas reads `font`: `"bold 12px Inter, sans-serif"`.
#[derive(Debug, Clone, PartialEq)]
pub struct Font {
    /// CSS pixels.
    pub size: f64,
    /// 100..=900; `bold` is 700.
    pub weight: u16,
    pub italic: bool,
    /// The first family named, quotes removed.
    pub family: String,
}

impl Default for Font {
    /// The canvas default, `10px sans-serif`.
    fn default() -> Font {
        Font { size: 10., weight: 400, italic: false, family: "sans-serif".into() }
    }
}

/// Parse a CSS `font` shorthand; `None` when it names no pixel size.
pub fn parse_font(s: &str) -> Option<Font> {
    let mut font = Font { family: String::new(), ..Font::default() };
    let mut size = None;
    let mut rest = String::new();
    for (i, token) in s.split_whitespace().enumerate() {
        if size.is_some() {
            if !rest.is_empty() {
                rest.push(' ');
            }
            rest.push_str(token);
            continue;
        }
        let t = token.to_ascii_lowercase();
        // `12px/1.2`: the line height is not the canvas'.
        let px = t.split('/').next().unwrap_or(&t);
        if let Some(n) = px.strip_suffix("px") {
            size = n.parse::<f64>().ok();
            continue;
        }
        match t.as_str() {
            "bold" | "bolder" => font.weight = 700,
            "lighter" => font.weight = 300,
            "normal" => {}
            "italic" | "oblique" => font.italic = true,
            _ => {
                if let Ok(w) = t.parse::<u16>() {
                    font.weight = w;
                } else if i > 3 {
                    return None;
                }
            }
        }
    }
    font.size = size?;
    let family = rest.split(',').next().unwrap_or("").trim().trim_matches(|c| c == '"' || c == '\'');
    font.family = if family.is_empty() { "sans-serif".into() } else { family.to_string() };
    Some(font)
}

/// A stroke's look.
#[derive(Debug, Clone, PartialEq)]
pub struct Stroke {
    pub width: f64,
    /// Dash and gap lengths, an even count (CSS pixels); empty is solid.
    pub dash: Vec<f64>,
    pub cap: LineCap,
    pub join: LineJoin,
}

/// What a host implements: five primitives in CSS pixels. Colours arrive
/// with `globalAlpha` already applied; `clip`, when set, bounds the paint.
pub trait Backend {
    fn fill_rect(&mut self, rect: Rect, color: Rgba, clip: Option<Rect>);
    fn fill_path(&mut self, path: &Path, color: Rgba, clip: Option<Rect>);
    fn stroke_path(&mut self, path: &Path, stroke: &Stroke, color: Rgba, clip: Option<Rect>);
    /// One line of text, its left edge at `x` and its alphabetic baseline at
    /// `y`.
    fn fill_text(&mut self, text: &str, x: f64, y: f64, font: &Font, color: Rgba, clip: Option<Rect>);
    /// The advance width of `text` in `font`.
    fn measure_text(&mut self, text: &str, font: &Font) -> f64;
    /// Ascent and descent of `font` above and below the alphabetic baseline,
    /// positive. The default is the usual proportions of a UI face.
    fn font_metrics(&mut self, font: &Font) -> (f64, f64) {
        (font.size * 0.8, font.size * 0.2)
    }
    /// Device pixels per CSS pixel.
    fn device_pixel_ratio(&self) -> f64 {
        1.
    }
}

/// `measureText`'s answer.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct TextMetrics {
    pub width: f64,
    pub actual_bounding_box_ascent: f64,
    pub actual_bounding_box_descent: f64,
}

#[derive(Debug, Clone)]
struct State {
    fill_style: String,
    fill: Rgba,
    stroke_style: String,
    stroke: Rgba,
    line_width: f64,
    line_cap: LineCap,
    line_join: LineJoin,
    line_dash: Vec<f64>,
    global_alpha: f64,
    font_css: String,
    font: Font,
    text_align: TextAlign,
    text_baseline: TextBaseline,
    shadow_color: String,
    shadow_blur: f64,
    clip: Option<Rect>,
}

impl Default for State {
    fn default() -> State {
        State {
            fill_style: "#000000".into(),
            fill: Rgba { r: 0., g: 0., b: 0., a: 1. },
            stroke_style: "#000000".into(),
            stroke: Rgba { r: 0., g: 0., b: 0., a: 1. },
            line_width: 1.,
            line_cap: LineCap::Butt,
            line_join: LineJoin::Miter,
            line_dash: Vec::new(),
            global_alpha: 1.,
            font_css: "10px sans-serif".into(),
            font: Font::default(),
            text_align: TextAlign::Start,
            text_baseline: TextBaseline::Alphabetic,
            shadow_color: "rgba(0, 0, 0, 0)".into(),
            shadow_blur: 0.,
            clip: None,
        }
    }
}

/// A Canvas 2D context over a [`Backend`]. Painters take `&mut Canvas`.
pub struct Canvas<'a> {
    backend: &'a mut dyn Backend,
    state: State,
    stack: Vec<State>,
    path: Path,
}

impl<'a> Canvas<'a> {
    pub fn new(backend: &'a mut dyn Backend) -> Canvas<'a> {
        Canvas { backend, state: State::default(), stack: Vec::new(), path: Path::default() }
    }

    // ── state ───────────────────────────────────────────────────────────

    pub fn save(&mut self) {
        self.stack.push(self.state.clone());
    }

    pub fn restore(&mut self) {
        if let Some(s) = self.stack.pop() {
            self.state = s;
        }
    }

    pub fn fill_style(&self) -> &str {
        &self.state.fill_style
    }

    /// An unparsable colour leaves the style as it was, as in the canvas.
    pub fn set_fill_style(&mut self, style: &str) {
        if let Some(c) = parse_color(style) {
            self.state.fill = c;
            self.state.fill_style = style.to_string();
        }
    }

    pub fn stroke_style(&self) -> &str {
        &self.state.stroke_style
    }

    pub fn set_stroke_style(&mut self, style: &str) {
        if let Some(c) = parse_color(style) {
            self.state.stroke = c;
            self.state.stroke_style = style.to_string();
        }
    }

    pub fn line_width(&self) -> f64 {
        self.state.line_width
    }

    pub fn set_line_width(&mut self, w: f64) {
        if w.is_finite() && w > 0. {
            self.state.line_width = w;
        }
    }

    pub fn line_cap(&self) -> LineCap {
        self.state.line_cap
    }

    pub fn set_line_cap(&mut self, cap: LineCap) {
        self.state.line_cap = cap;
    }

    pub fn line_join(&self) -> LineJoin {
        self.state.line_join
    }

    pub fn set_line_join(&mut self, join: LineJoin) {
        self.state.line_join = join;
    }

    pub fn line_dash(&self) -> &[f64] {
        &self.state.line_dash
    }

    /// An odd list repeats itself, as in the canvas; a negative or
    /// non-finite entry leaves the dash as it was.
    pub fn set_line_dash(&mut self, segments: &[f64]) {
        if segments.iter().any(|v| !v.is_finite() || *v < 0.) {
            return;
        }
        let mut d = segments.to_vec();
        if d.len() % 2 == 1 {
            d.extend_from_slice(segments);
        }
        if d.iter().all(|v| *v == 0.) {
            d.clear();
        }
        self.state.line_dash = d;
    }

    pub fn global_alpha(&self) -> f64 {
        self.state.global_alpha
    }

    pub fn set_global_alpha(&mut self, a: f64) {
        if (0. ..=1.).contains(&a) {
            self.state.global_alpha = a;
        }
    }

    pub fn font(&self) -> &str {
        &self.state.font_css
    }

    pub fn set_font(&mut self, font: &str) {
        if let Some(f) = parse_font(font) {
            self.state.font = f;
            self.state.font_css = font.to_string();
        }
    }

    pub fn text_align(&self) -> TextAlign {
        self.state.text_align
    }

    pub fn set_text_align(&mut self, align: TextAlign) {
        self.state.text_align = align;
    }

    pub fn text_baseline(&self) -> TextBaseline {
        self.state.text_baseline
    }

    pub fn set_text_baseline(&mut self, baseline: TextBaseline) {
        self.state.text_baseline = baseline;
    }

    /// Kept for the state, not painted: no backend draws shadows.
    pub fn set_shadow_color(&mut self, color: &str) {
        self.state.shadow_color = color.to_string();
    }

    pub fn set_shadow_blur(&mut self, blur: f64) {
        self.state.shadow_blur = blur;
    }

    pub fn shadow_blur(&self) -> f64 {
        self.state.shadow_blur
    }

    pub fn device_pixel_ratio(&self) -> f64 {
        self.backend.device_pixel_ratio()
    }

    fn alpha(&self, c: Rgba) -> Rgba {
        c.with_alpha(c.a * self.state.global_alpha as f32)
    }

    fn visible(&self, c: Rgba) -> bool {
        c.a > 0. && self.state.clip.is_none_or(|r| r.w > 0. && r.h > 0.)
    }

    // ── rectangles ──────────────────────────────────────────────────────

    pub fn fill_rect(&mut self, x: f64, y: f64, w: f64, h: f64) {
        if !(x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite()) || w == 0. || h == 0. {
            return;
        }
        let c = self.alpha(self.state.fill);
        if self.visible(c) {
            self.backend.fill_rect(Rect::new(x, y, w, h), c, self.state.clip);
        }
    }

    pub fn stroke_rect(&mut self, x: f64, y: f64, w: f64, h: f64) {
        let saved = std::mem::take(&mut self.path);
        self.rect(x, y, w, h);
        self.stroke();
        self.path = saved;
    }

    /// The host clears its surface each frame: nothing to erase.
    pub fn clear_rect(&mut self, _x: f64, _y: f64, _w: f64, _h: f64) {}

    // ── paths ───────────────────────────────────────────────────────────

    pub fn begin_path(&mut self) {
        self.path.subpaths.clear();
    }

    pub fn move_to(&mut self, x: f64, y: f64) {
        if !(x.is_finite() && y.is_finite()) {
            return;
        }
        self.path.subpaths.push(SubPath { points: vec![(x, y)], closed: false });
    }

    pub fn line_to(&mut self, x: f64, y: f64) {
        if !(x.is_finite() && y.is_finite()) {
            return;
        }
        self.path.current().points.push((x, y));
    }

    pub fn rect(&mut self, x: f64, y: f64, w: f64, h: f64) {
        if !(x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite()) {
            return;
        }
        self.path.subpaths.push(SubPath {
            points: vec![(x, y), (x + w, y), (x + w, y + h), (x, y + h)],
            closed: true,
        });
        // A rect leaves the pen at its origin, as in the canvas.
        self.path.subpaths.push(SubPath { points: vec![(x, y)], closed: false });
    }

    pub fn close_path(&mut self) {
        let start = self.path.subpaths.last().and_then(|s| s.points.first().copied());
        if let Some(s) = self.path.subpaths.last_mut() {
            s.closed = true;
        }
        // The next segment starts where the closed one did.
        if let Some(p) = start {
            self.path.subpaths.push(SubPath { points: vec![p], closed: false });
        }
    }

    /// An arc of the circle at (`x`, `y`), from `start` to `end` radians,
    /// clockwise unless `counterclockwise`; joined to the current point.
    pub fn arc(&mut self, x: f64, y: f64, radius: f64, start: f64, end: f64, counterclockwise: bool) {
        if !(x.is_finite() && y.is_finite() && radius.is_finite() && start.is_finite() && end.is_finite()) || radius < 0. {
            return;
        }
        // The canvas' sweep: a full turn past 2π, else the difference
        // brought into one turn in the direction asked.
        let tau = 2. * PI;
        let sweep = if counterclockwise {
            let d = start - end;
            if d >= tau { -tau } else { -d.rem_euclid(tau) }
        } else {
            let d = end - start;
            if d >= tau { tau } else { d.rem_euclid(tau) }
        };
        let steps = ((sweep.abs() * radius.max(1.)) / 2.).ceil().clamp(4., 256.) as usize;
        let sub = self.path.current();
        for i in 0..=steps {
            let a = start + sweep * i as f64 / steps as f64;
            sub.points.push((x + radius * a.cos(), y + radius * a.sin()));
        }
    }

    /// A corner rounded with `radius` between the current point, (`x1`,
    /// `y1`) and (`x2`, `y2`), as `arcTo` draws it.
    pub fn arc_to(&mut self, x1: f64, y1: f64, x2: f64, y2: f64, radius: f64) {
        let Some((x0, y0)) = self.path.last_point() else {
            self.move_to(x1, y1);
            return;
        };
        let (v1x, v1y) = (x0 - x1, y0 - y1);
        let (v2x, v2y) = (x2 - x1, y2 - y1);
        let (l1, l2) = ((v1x * v1x + v1y * v1y).sqrt(), (v2x * v2x + v2y * v2y).sqrt());
        let cross = v1x * v2y - v1y * v2x;
        if radius <= 0. || l1 == 0. || l2 == 0. || cross.abs() < 1e-12 {
            self.line_to(x1, y1);
            return;
        }
        let cos = ((v1x * v2x + v1y * v2y) / (l1 * l2)).clamp(-1., 1.);
        let angle = cos.acos();
        let tan = radius / (angle / 2.).tan();
        let (t1x, t1y) = (x1 + v1x / l1 * tan, y1 + v1y / l1 * tan);
        let (t2x, t2y) = (x1 + v2x / l2 * tan, y1 + v2y / l2 * tan);
        // The centre lies along the bisector, `radius / sin(angle / 2)` away.
        let (bx, by) = (v1x / l1 + v2x / l2, v1y / l1 + v2y / l2);
        let bl = (bx * bx + by * by).sqrt();
        let d = radius / (angle / 2.).sin();
        let (cx, cy) = (x1 + bx / bl * d, y1 + by / bl * d);
        let a0 = (t1y - cy).atan2(t1x - cx);
        let a1 = (t2y - cy).atan2(t2x - cx);
        self.line_to(t1x, t1y);
        self.arc(cx, cy, radius, a0, a1, cross > 0.);
    }

    pub fn fill(&mut self) {
        let c = self.alpha(self.state.fill);
        if self.visible(c) && self.path.subpaths.iter().any(|s| s.points.len() > 2) {
            let path = Path {
                subpaths: self.path.subpaths.iter().filter(|s| s.points.len() > 2).cloned().collect(),
            };
            self.backend.fill_path(&path, c, self.state.clip);
        }
    }

    pub fn stroke(&mut self) {
        let c = self.alpha(self.state.stroke);
        if self.visible(c) && self.path.subpaths.iter().any(|s| s.points.len() > 1) {
            let path = Path {
                subpaths: self.path.subpaths.iter().filter(|s| s.points.len() > 1).cloned().collect(),
            };
            let stroke = Stroke {
                width: self.state.line_width,
                dash: self.state.line_dash.clone(),
                cap: self.state.line_cap,
                join: self.state.line_join,
            };
            self.backend.stroke_path(&path, &stroke, c, self.state.clip);
        }
    }

    /// Clip to the bounds of the current path (every clip the widget makes
    /// is a rectangle), within the clip already set.
    pub fn clip(&mut self) {
        let Some(b) = self.path.bounds() else {
            self.state.clip = Some(Rect { x: 0., y: 0., w: 0., h: 0. });
            return;
        };
        self.state.clip = Some(match self.state.clip {
            Some(c) => c.intersect(&b),
            None => b,
        });
    }

    // ── text ────────────────────────────────────────────────────────────

    pub fn measure_text(&mut self, text: &str) -> TextMetrics {
        let width = self.backend.measure_text(text, &self.state.font);
        let (ascent, descent) = self.backend.font_metrics(&self.state.font);
        TextMetrics { width, actual_bounding_box_ascent: ascent, actual_bounding_box_descent: descent }
    }

    pub fn fill_text(&mut self, text: &str, x: f64, y: f64) {
        if text.is_empty() || !(x.is_finite() && y.is_finite()) {
            return;
        }
        let c = self.alpha(self.state.fill);
        if !self.visible(c) {
            return;
        }
        let font = self.state.font.clone();
        let width = match self.state.text_align {
            TextAlign::Left | TextAlign::Start => 0.,
            _ => self.backend.measure_text(text, &font),
        };
        let left = match self.state.text_align {
            TextAlign::Left | TextAlign::Start => x,
            TextAlign::Right | TextAlign::End => x - width,
            TextAlign::Center => x - width / 2.,
        };
        let (ascent, descent) = self.backend.font_metrics(&font);
        let baseline = match self.state.text_baseline {
            TextBaseline::Alphabetic => y,
            TextBaseline::Top | TextBaseline::Hanging => y + ascent,
            TextBaseline::Middle => y + (ascent - descent) / 2.,
            TextBaseline::Bottom | TextBaseline::Ideographic => y - descent,
        };
        self.backend.fill_text(text, left, baseline, &font, c, self.state.clip);
    }
}

/// A backend that keeps what it was asked to paint: for tests, and for a
/// painter's output checked without a window.
#[derive(Debug, Default)]
pub struct Recording {
    pub ops: Vec<Op>,
    /// Width of one character, for `measure_text`.
    pub char_width: f64,
    pub dpr: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    FillRect { rect: Rect, color: Rgba, clip: Option<Rect> },
    FillPath { path: Path, color: Rgba, clip: Option<Rect> },
    StrokePath { path: Path, stroke: Stroke, color: Rgba, clip: Option<Rect> },
    Text { text: String, x: f64, y: f64, font: Font, color: Rgba, clip: Option<Rect> },
}

impl Recording {
    pub fn new() -> Recording {
        Recording { ops: Vec::new(), char_width: 6., dpr: 1. }
    }

    /// The text painted, in order.
    pub fn texts(&self) -> Vec<&str> {
        self.ops
            .iter()
            .filter_map(|o| match o {
                Op::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }
}

impl Backend for Recording {
    fn fill_rect(&mut self, rect: Rect, color: Rgba, clip: Option<Rect>) {
        self.ops.push(Op::FillRect { rect, color, clip });
    }

    fn fill_path(&mut self, path: &Path, color: Rgba, clip: Option<Rect>) {
        self.ops.push(Op::FillPath { path: path.clone(), color, clip });
    }

    fn stroke_path(&mut self, path: &Path, stroke: &Stroke, color: Rgba, clip: Option<Rect>) {
        self.ops.push(Op::StrokePath { path: path.clone(), stroke: stroke.clone(), color, clip });
    }

    fn fill_text(&mut self, text: &str, x: f64, y: f64, font: &Font, color: Rgba, clip: Option<Rect>) {
        self.ops.push(Op::Text { text: text.to_string(), x, y, font: font.clone(), color, clip });
    }

    fn measure_text(&mut self, text: &str, _font: &Font) -> f64 {
        text.chars().count() as f64 * self.char_width
    }

    fn device_pixel_ratio(&self) -> f64 {
        self.dpr
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_read_as_the_canvas_reads_them() {
        let c = parse_color("#26a69a").unwrap();
        assert_eq!(c.to_hex(), "#26a69a");
        assert_eq!(parse_color("rgba(255, 0, 0, 0.5)").unwrap().a, 0.5);
        assert_eq!(parse_color("rgb(0 128 0 / 25%)").unwrap().a, 0.25);
        assert_eq!(parse_color("#fff8").unwrap().to_hex(), "#ffffff88");
        assert_eq!(parse_color("transparent").unwrap().a, 0.);
        assert!(parse_color("hsl(120, 100%, 50%)").unwrap().g > 0.99);
        assert!(parse_color("nonsense").is_none());
    }

    #[test]
    fn fonts_read_size_weight_and_family() {
        let f = parse_font("bold 12px \"Inter\", sans-serif").unwrap();
        assert_eq!((f.size, f.weight, f.family.as_str()), (12., 700, "Inter"));
        let f = parse_font("500 11px/1.2 -apple-system, sans-serif").unwrap();
        assert_eq!((f.size, f.weight, f.family.as_str()), (11., 500, "-apple-system"));
        assert!(parse_font("large").is_none());
    }

    #[test]
    fn state_saves_and_alpha_applies() {
        let mut rec = Recording::new();
        {
            let mut ctx = Canvas::new(&mut rec);
            ctx.set_fill_style("#ff0000");
            ctx.save();
            ctx.set_global_alpha(0.5);
            ctx.set_fill_style("not a colour");
            ctx.fill_rect(0., 0., 10., 10.);
            ctx.restore();
            ctx.fill_rect(0., 0., 10., 10.);
            ctx.set_text_align(TextAlign::Right);
            ctx.set_text_baseline(TextBaseline::Middle);
            ctx.set_font("10px x");
            ctx.fill_text("abc", 100., 50.);
        }
        let Op::FillRect { color, .. } = &rec.ops[0] else { panic!() };
        assert_eq!((color.r, color.a), (1., 0.5));
        let Op::FillRect { color, .. } = &rec.ops[1] else { panic!() };
        assert_eq!(color.a, 1.);
        let Op::Text { x, y, .. } = &rec.ops[2] else { panic!() };
        assert_eq!((*x, *y), (100. - 18., 50. + 3.));
    }

    #[test]
    fn a_rect_path_clips_and_a_closed_path_fills() {
        let mut rec = Recording::new();
        {
            let mut ctx = Canvas::new(&mut rec);
            ctx.begin_path();
            ctx.rect(10., 10., 100., 50.);
            ctx.clip();
            ctx.begin_path();
            ctx.move_to(0., 0.);
            ctx.line_to(20., 0.);
            ctx.line_to(20., 20.);
            ctx.close_path();
            ctx.fill();
            ctx.set_line_dash(&[4.]);
            ctx.stroke();
        }
        let Op::FillPath { path, clip, .. } = &rec.ops[0] else { panic!() };
        assert_eq!(*clip, Some(Rect { x: 10., y: 10., w: 100., h: 50. }));
        assert!(path.subpaths[0].closed);
        let Op::StrokePath { stroke, .. } = &rec.ops[1] else { panic!() };
        assert_eq!(stroke.dash, vec![4., 4.]);
    }

    #[test]
    fn an_arc_ends_where_it_says() {
        let mut rec = Recording::new();
        {
            let mut ctx = Canvas::new(&mut rec);
            ctx.begin_path();
            ctx.arc(50., 50., 10., 0., PI, false);
            ctx.stroke();
        }
        let Op::StrokePath { path, .. } = &rec.ops[0] else { panic!() };
        let pts = &path.subpaths[0].points;
        let (fx, fy) = pts[0];
        let (lx, ly) = *pts.last().unwrap();
        assert!((fx - 60.).abs() < 1e-9 && (fy - 50.).abs() < 1e-9);
        assert!((lx - 40.).abs() < 1e-9 && (ly - 50.).abs() < 1e-6);
        // Clockwise on screen (y down): through the bottom.
        assert!(pts[pts.len() / 2].1 > 55.);
    }
}
