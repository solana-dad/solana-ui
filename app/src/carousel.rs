//! A strip of buttons that never shrink: when the room runs out the strip
//! slides instead. The wheel eases it a notch at a time (a row takes the
//! wheel's turn too, most mice turn only one way), a trackpad is followed
//! as it moves, a drag carries it and flings it on at the release, and the
//! chevron at an end with more behind it pages it on. The ends fade into
//! what is behind the strip.
//!
//! The state is kept by the window under the strip's id, so any view can
//! hold one: [`carousel`] is all a view calls.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme::Palette;
use crate::ui;
use crate::zoom::px;

/// How far a press moves before it is a drag and no longer a click.
const SLOP: f32 = 4.;
/// The easing's rate: nine tenths of the way in about 160 ms.
const RATE: f32 = 14.;
/// How long a fling coasts on the release's speed, in seconds.
const COAST: f32 = 0.14;
/// An end's fade, with its chevron.
const FADE: f32 = 26.;

#[derive(Default)]
pub struct Glide {
    handle: ScrollHandle,
    /// Where the strip is headed, in pixels from its start.
    target: f32,
    press: Option<Press>,
    /// The last eased frame, while easing.
    last: Option<Instant>,
}

struct Press {
    /// The pointer along the axis, and the strip's position, at the press.
    at: f32,
    from: f32,
    dragging: bool,
    /// The last move (when, where) and the strip's speed then, in px/s.
    sample: (Instant, f32),
    speed: f32,
}

fn along(axis: Axis, p: Point<Pixels>) -> f32 {
    f32::from(match axis {
        Axis::Horizontal => p.x,
        Axis::Vertical => p.y,
    })
}

fn span(axis: Axis, s: Size<Pixels>) -> f32 {
    f32::from(match axis {
        Axis::Horizontal => s.width,
        Axis::Vertical => s.height,
    })
}

impl Glide {
    fn pos(&self, axis: Axis) -> f32 {
        -along(axis, self.handle.offset())
    }

    fn max(&self, axis: Axis) -> f32 {
        along(axis, self.handle.max_offset())
    }

    /// In the window's pixels, as the offset was read.
    fn set_pos(&self, axis: Axis, v: f32) {
        let v = gpui_kit::px(-v);
        self.handle.set_offset(match axis {
            Axis::Horizontal => point(v, Pixels::ZERO),
            Axis::Vertical => point(Pixels::ZERO, v),
        });
    }

    fn dragging(&self) -> bool {
        self.press.as_ref().is_some_and(|p| p.dragging)
    }

    /// One frame of the easing toward the target: whether it goes on.
    fn step(&mut self, axis: Axis, reduce_motion: bool) -> bool {
        self.target = self.target.clamp(0., self.max(axis));
        let pos = self.pos(axis);
        let gap = self.target - pos;
        if self.dragging() || gap.abs() < 0.5 || reduce_motion {
            if !self.dragging() && gap != 0. {
                self.set_pos(axis, self.target);
            }
            self.last = None;
            return false;
        }
        let now = Instant::now();
        let dt = self.last.map_or(1. / 60., |t| now.duration_since(t).as_secs_f32()).clamp(1. / 240., 1. / 20.);
        self.last = Some(now);
        self.set_pos(axis, pos + gap * (1. - (-RATE * dt).exp()));
        true
    }

    /// The wheel or the trackpad over the strip: whether it took it.
    fn wheel(&mut self, axis: Axis, e: &ScrollWheelEvent, line: Pixels) -> bool {
        let d = e.delta.pixel_delta(line);
        let delta = f32::from(match axis {
            Axis::Horizontal if !d.x.is_zero() => d.x,
            Axis::Horizontal => d.y,
            Axis::Vertical => d.y,
        });
        let max = self.max(axis);
        let from = self.target.clamp(0., max);
        let to = (from - delta).clamp(0., max);
        if (to - from).abs() < 0.01 {
            return false;
        }
        self.target = to;
        if e.delta.precise() {
            // A trackpad's own motion, momentum included: followed, not eased.
            self.set_pos(axis, to);
            self.last = None;
        }
        true
    }

    fn press(&mut self, axis: Axis, at: Point<Pixels>) {
        let pos = self.pos(axis);
        // A press stops a glide where it is, as a finger on a list does.
        self.target = pos;
        self.last = None;
        let at = along(axis, at);
        self.press = Some(Press { at, from: pos, dragging: false, sample: (Instant::now(), at), speed: 0. });
    }

    /// The pointer moved with the button down: whether the strip moved.
    fn drag(&mut self, axis: Axis, at: Point<Pixels>) -> bool {
        let max = self.max(axis);
        let Some(press) = self.press.as_mut() else { return false };
        let at = along(axis, at);
        if !press.dragging {
            if (at - press.at).abs() < SLOP || max <= 0. {
                return false;
            }
            press.dragging = true;
        }
        let now = Instant::now();
        let dt = now.duration_since(press.sample.0).as_secs_f32();
        if dt > 0. {
            press.speed = 0.7 * (press.sample.1 - at) / dt + 0.3 * press.speed;
            press.sample = (now, at);
        }
        let to = (press.from - (at - press.at)).clamp(0., max);
        self.target = to;
        self.set_pos(axis, to);
        true
    }

    /// The button came up: whether it ended a drag, and so is not a click.
    fn release(&mut self, axis: Axis) -> bool {
        let Some(press) = self.press.take() else { return false };
        if !press.dragging {
            return false;
        }
        // Coast on the release's speed, if the pointer was still moving.
        let speed = if press.sample.0.elapsed().as_secs_f32() < 0.08 { press.speed } else { 0. };
        self.target = (self.pos(axis) + speed * COAST).clamp(0., self.max(axis));
        true
    }

    /// Most of a screen on, toward the end (`1.`) or the start (`-1.`).
    fn page(&mut self, axis: Axis, dir: f32) {
        let step = (span(axis, self.handle.bounds().size) * 0.7).max(48.);
        self.target = (self.target + dir * step).clamp(0., self.max(axis));
    }
}

/// `content` along `axis`, sliding when it does not fit. The content keeps
/// its size: its children should be `flex_none`, and a `flex_1` among them
/// takes the room left while there is some. `bg` is what the strip sits
/// on, for the fades. The strip is the size the caller gives it.
pub fn carousel(
    id: &'static str,
    axis: Axis,
    content: Div,
    bg: Hsla,
    p: &Palette,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let glide = window.use_keyed_state(id, cx, |_, _| Glide::default());
    let reduce = cx.reduce_motion();
    let (moving, pos, max, handle) = glide.update(cx, |g, _| {
        let moving = g.step(axis, reduce);
        (moving, g.pos(axis), g.max(axis), g.handle.clone())
    });
    if moving {
        window.request_animation_frame();
    }
    let horizontal = axis == Axis::Horizontal;
    let content = content.flex_none().map(|d| if horizontal { d.min_w_full() } else { d.min_h_full() });
    let scroller = div()
        .id(id)
        .size_full()
        .flex()
        .when(!horizontal, |d| d.flex_col())
        .overflow_hidden()
        .track_scroll(&handle)
        .child(content);

    let edge = |start: bool| {
        let (angle, name) = match (horizontal, start) {
            (true, true) => (90., "chevron-left"),
            (true, false) => (270., "chevron-right"),
            (false, true) => (180., "chevron-up"),
            (false, false) => (0., "chevron-down"),
        };
        let g = glide.clone();
        let group = if start { "glide-start" } else { "glide-end" };
        div()
            .id(if start { "glide-start" } else { "glide-end" })
            .group(group)
            .absolute()
            .map(|d| match (horizontal, start) {
                (true, true) => d.left_0().top_0().bottom_0().w(px(FADE)).pl(px(3.)),
                (true, false) => d.right_0().top_0().bottom_0().w(px(FADE)).pr(px(3.)).justify_end(),
                (false, true) => d.top_0().left_0().right_0().h(px(FADE)).pt(px(2.)).flex_col(),
                (false, false) => d.bottom_0().left_0().right_0().h(px(FADE)).pb(px(2.)).flex_col().justify_end(),
            })
            .flex()
            .items_center()
            .bg(linear_gradient(angle, linear_color_stop(bg, 0.5), linear_color_stop(bg.opacity(0.), 1.)))
            .cursor_pointer()
            .occlude()
            .on_click(move |_, _, cx| {
                g.update(cx, |g, cx| {
                    g.page(axis, if start { -1. } else { 1. });
                    cx.notify();
                })
            })
            .child(
                ui::icon(name)
                    .size(px(14.))
                    .text_color(p.muted)
                    .group_hover(group, |s| s.text_color(p.text)),
            )
    };

    let g = glide.clone();
    let probe = canvas(
        move |bounds, window, _| {
            // The first layout, or a resize, moved the ends: draw them again.
            let (now_pos, now_max) = (-along(axis, handle.offset()), along(axis, handle.max_offset()));
            if (now_max - max).abs() > 0.5 || (now_pos - pos).abs() > 0.5 {
                window.request_animation_frame();
            }
            // Above the buttons and blocking none of them, so the strip
            // hears the wheel and the drag wherever they start in it.
            window.insert_hitbox(bounds, HitboxBehavior::Normal)
        },
        move |_, hitbox, window, cx| {
            if g.read(cx).dragging() {
                window.set_window_cursor_style(CursorStyle::ClosedHand);
            }
            let line = window.line_height();
            window.on_mouse_event({
                let (g, hitbox) = (g.clone(), hitbox.clone());
                move |e: &ScrollWheelEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble || !hitbox.should_handle_scroll(window) {
                        return;
                    }
                    let took = g.update(cx, |g, cx| {
                        let took = g.wheel(axis, e, line);
                        if took {
                            cx.notify();
                        }
                        took
                    });
                    if took {
                        cx.stop_propagation();
                    }
                }
            });
            window.on_mouse_event({
                let (g, hitbox) = (g.clone(), hitbox.clone());
                move |e: &MouseDownEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture && e.button == MouseButton::Left && hitbox.is_hovered(window) {
                        g.update(cx, |g, _| g.press(axis, e.position));
                    }
                }
            });
            window.on_mouse_event({
                let g = g.clone();
                move |e: &MouseMoveEvent, phase, _, cx| {
                    if phase != DispatchPhase::Capture || g.read(cx).press.is_none() {
                        return;
                    }
                    g.update(cx, |g, cx| {
                        if e.pressed_button != Some(MouseButton::Left) {
                            // Released where the window did not hear it.
                            g.press = None;
                        } else if g.drag(axis, e.position) {
                            cx.notify();
                        }
                    });
                }
            });
            window.on_mouse_event({
                let g = g.clone();
                move |_: &MouseUpEvent, phase, _, cx| {
                    if phase != DispatchPhase::Capture || g.read(cx).press.is_none() {
                        return;
                    }
                    let dragged = g.update(cx, |g, cx| {
                        let dragged = g.release(axis);
                        cx.notify();
                        dragged
                    });
                    // A drag that ends on a button does not click it.
                    if dragged {
                        cx.stop_propagation();
                    }
                }
            });
        },
    )
    // Insets, or it would sit where it falls in the flow: past the strip.
    .absolute()
    .top_0()
    .left_0()
    .size_full();

    div()
        .relative()
        .overflow_hidden()
        .child(scroller)
        .when(pos > 0.5, |d| d.child(edge(true)))
        .when(pos < max - 0.5, |d| d.child(edge(false)))
        .child(probe)
}

/// How long each volume / liquidity / trades figure stays before the next.
const METRICS_HOLD: Duration = Duration::from_millis(2_600);

/// The strips' shared clock: every row shows the same figure at once, and
/// one wake moves them all.
fn metrics_phase(now: Instant) -> (u8, Instant) {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    let epoch = *EPOCH.get_or_init(|| now);
    let hold = METRICS_HOLD.as_millis();
    let n = now.saturating_duration_since(epoch).as_millis() / hold;
    let next = epoch + Duration::from_millis(((n + 1) * hold) as u64);
    ((n % 3) as u8, next)
}

/// A row's volume, liquidity and trades: an icon and a figure each.
#[derive(Clone)]
pub struct Figures {
    pub items: [(&'static str, SharedString); 3],
    pub icon: Hsla,
    pub text: Hsla,
}

const FIGURE_ICON: f32 = 10.;
const FIGURE_TEXT: f32 = 10.;
/// Between a figure's icon and its words.
const FIGURE_GAP: f32 = 2.;
/// Between two figures.
const FIGURES_GAP: f32 = 8.;

/// The figures in a row, at their own width. [`Strips`] paints the same.
pub fn figures(f: &Figures) -> Div {
    let item = |(icon, v): &(&'static str, SharedString)| {
        div()
            .flex()
            .flex_none()
            .gap(px(FIGURE_GAP))
            .items_center()
            .child(ui::icon(icon).size(px(FIGURE_ICON)).text_color(f.icon))
            .child(div().text_size(px(FIGURE_TEXT)).text_color(f.text).child(v.clone()))
    };
    div()
        .flex()
        .flex_none()
        .gap(px(FIGURES_GAP))
        .items_center()
        .font_features(ui::tabular())
        .children(f.items.iter().map(item))
}

/// Where a strip is drawn, as its row last laid it out.
#[derive(Clone)]
struct Slot {
    id: SharedString,
    bounds: Bounds<Pixels>,
    /// What of it shows: the list scrolls rows out of sight.
    clip: Bounds<Pixels>,
    figures: Figures,
}

thread_local! {
    /// By list, its strips' slots as its rows were last laid out. A list
    /// kept as it was drawn keeps them.
    static SLOTS: RefCell<HashMap<usize, Vec<Slot>>> = RefCell::default();
}

/// At the head of list `list`, before its rows: its slots are laid out
/// again with them.
pub fn strip_slots(list: usize) -> impl IntoElement {
    canvas(
        move |_, _, _| SLOTS.with_borrow_mut(|s| s.entry(list).or_default().clear()),
        |_, _, _, _| {},
    )
    .absolute()
    .size_0()
}

/// Volume, liquidity and trades in a row when they fit; when they do not,
/// the strip glides through them on its own. The row only holds its place:
/// [`Strips`] draws it, so a glide draws no list again.
pub fn metrics_strip(list: usize, id: SharedString, f: Figures) -> Div {
    let probe = canvas(
        move |bounds, window, _| {
            let clip = window.content_mask().bounds.intersect(&bounds);
            SLOTS.with_borrow_mut(|s| s.entry(list).or_default().push(Slot { id, bounds, clip, figures: f }));
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full();
    // The figures' line, as tall as their words make it.
    let line_h = (f32::from(px(FIGURE_TEXT)) * PHI).round();
    div().relative().flex_1().min_w_0().h(gpui_kit::px(line_h)).child(probe)
}

/// GPUI's default line height, a text's size times this: GPUI's own figure
/// for the golden ratio, written as it writes it.
#[allow(clippy::approx_constant)]
const PHI: f32 = 1.618_034;

/// The figures inline, still: a row sliding in, which [`Strips`] could not
/// follow.
pub fn metrics_inline(f: &Figures) -> Div {
    div().flex().flex_1().min_w_0().overflow_hidden().child(figures(f))
}

#[derive(Default)]
struct StripGlide {
    pos: f32,
    last: Option<Instant>,
    seen: bool,
}

impl StripGlide {
    /// One frame toward `target`: whether it goes on.
    fn step(&mut self, target: f32, reduce_motion: bool) -> bool {
        let gap = target - self.pos;
        if gap.abs() < 0.5 || reduce_motion {
            self.pos = target;
            self.last = None;
            return false;
        }
        let now = Instant::now();
        let dt = self.last.map_or(1. / 60., |t| now.duration_since(t).as_secs_f32()).clamp(1. / 240., 1. / 20.);
        self.last = Some(now);
        self.pos += gap * (1. - (-RATE * dt).exp());
        true
    }
}

/// The strips of the lists under it, drawn over their slots: a view of its
/// own, so a glide draws this and the desk around it again, the lists kept
/// as they were. It comes after the lists, and reads their slots as they
/// were laid out in the same frame.
#[derive(Default)]
pub struct Strips {
    glides: HashMap<SharedString, StripGlide>,
    /// The next figure's time, when a wake is set for it.
    wake: Option<Instant>,
}

impl Render for Strips {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity();
        canvas(
            move |_, window, cx| {
                let slots: Vec<Slot> = SLOTS.with_borrow(|s| s.values().flatten().cloned().collect());
                let (index, next) = metrics_phase(Instant::now());
                let reduce = cx.reduce_motion();
                let view = this.entity_id();
                // The figures' words as `figures` sets them, shaped here and
                // painted without a layout: a strip a frame costs its glyphs.
                let mut style = window.text_style();
                style.font_size = px(FIGURE_TEXT).into();
                style.font_features = ui::tabular();
                let rem = window.rem_size();
                let line_h = style.line_height_in_pixels(rem);
                let font_px = style.font_size.to_pixels(rem);
                let (icon, gap, between) = (px(FIGURE_ICON), px(FIGURE_GAP), px(FIGURES_GAP));
                this.update(cx, |strips, cx| {
                    strips.glides.values_mut().for_each(|g| g.seen = false);
                    let (mut moving, mut wide) = (false, false);
                    let mut drawn = Vec::with_capacity(slots.len());
                    for slot in slots {
                        let f = &slot.figures;
                        let lines: Vec<_> = f
                            .items
                            .iter()
                            .map(|(name, v)| {
                                style.color = f.text;
                                let run = style.to_run(v.len());
                                (crate::assets::path(name), window.text_system().shape_line(v.clone(), font_px, &[run], None))
                            })
                            .collect();
                        let width = lines.iter().map(|(_, l)| icon + gap + l.width).sum::<Pixels>() + between * 2.;
                        let max = f32::from(width - slot.bounds.size.width).max(0.);
                        let target = match index {
                            _ if max <= 0.5 => 0.,
                            0 => 0.,
                            1 => max / 2.,
                            _ => max,
                        };
                        let glide = strips.glides.entry(slot.id.clone()).or_default();
                        glide.seen = true;
                        moving |= glide.step(target, reduce);
                        wide |= max > 0.5;
                        let top = slot.bounds.top() + (slot.bounds.size.height - line_h) / 2.;
                        let mut x = slot.bounds.left() - gpui_kit::px(glide.pos);
                        let mut items = Vec::with_capacity(lines.len());
                        for (path, line) in lines {
                            let glyph = Bounds::new(point(x, top + (line_h - icon) / 2.), size(icon, icon));
                            let at = point(x + icon + gap, top);
                            x = at.x + line.width + between;
                            items.push((path, glyph, line, at));
                        }
                        drawn.push((items, f.icon, ContentMask { bounds: slot.clip }));
                    }
                    strips.glides.retain(|_, g| g.seen);
                    if moving {
                        window.request_animation_frame();
                    } else if wide && strips.wake != Some(next) {
                        // Still, and too wide: drawn again when the next
                        // figure is due.
                        strips.wake = Some(next);
                        window
                            .spawn(cx, async move |cx| {
                                cx.background_executor().timer(next.saturating_duration_since(Instant::now())).await;
                                let _ = cx.update(|_, cx| cx.notify(view));
                            })
                            .detach();
                    }
                    (drawn, line_h)
                })
            },
            move |_, (drawn, line_h), window, cx| {
                for (items, color, mask) in drawn {
                    window.with_content_mask(Some(mask), |window| {
                        for (path, glyph, line, at) in items {
                            let _ = window.paint_svg(glyph, path, None, TransformationMatrix::unit(), color, cx);
                            let _ = line.paint(at, line_h, TextAlign::Left, None, window, cx);
                        }
                    });
                }
            },
        )
        .absolute()
        .size_full()
    }
}

