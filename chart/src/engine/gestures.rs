//! Port of raze-charts `src/engine/gestures.ts`.
//!
//! Pointer / pinch / keyboard coordinator for the finance widget. It takes
//! the host's input and routes each gesture to the interaction handlers
//! registered in `./interaction/handlers.rs` (run by priority). The active
//! drag lives in `./interaction/session.rs`; pan, zoom, axis, drawing and
//! trading behaviour live in `./interaction/*`.
//!
//! The controller is a field of the chart (`chart.gestures`), so its entry
//! points are associated functions taking the chart. The host (a GPUI
//! window) calls them with input in the chart element's CSS pixels:
//!
//! - [`GestureController::pointer_move`], [`pointer_down`](GestureController::pointer_down),
//!   [`pointer_up`](GestureController::pointer_up) (the TypeScript listened at the
//!   window: send it wherever the pointer is released, as pointer capture does),
//!   [`pointer_cancel`](GestureController::pointer_cancel),
//!   [`pointer_leave`](GestureController::pointer_leave): one `pointer_id`
//!   per contact, so two touch contacts pinch;
//! - [`GestureController::wheel`] (a trackpad pinch is a ctrl wheel),
//!   [`dbl_click`](GestureController::dbl_click);
//! - [`GestureController::key_down`] while the chart has focus (it also
//!   takes Ctrl/Cmd+Z and Ctrl/Cmd+Shift+Z / Ctrl/Cmd+Y for undo/redo), and for
//!   Escape while [`GestureController::busy`] wherever focus is;
//!   [`focus`](GestureController::focus) / [`blur`](GestureController::blur);
//! - [`GestureController::animation_frame`] once per painted frame, and
//!   [`GestureController::poll`] from a timer while
//!   [`long_press_deadline`](GestureController::long_press_deadline) is set.
//!
//! Each returns whether the event was handled (the TypeScript's
//! `preventDefault()`). What the TypeScript wrote into the DOM is state the
//! host reads each frame: [`cursor`](GestureController::cursor),
//! [`tooltip`](GestureController::tooltip),
//! [`text_edit`](GestureController::text_edit) (with
//! [`commit_text_edit`](GestureController::commit_text_edit) /
//! [`cancel_text_edit`](GestureController::cancel_text_edit)),
//! [`focus_ring`](GestureController::focus_ring) and
//! [`take_focus_request`](GestureController::take_focus_request).

use std::time::Instant;

use crate::canvas::Rect;
use crate::chart::Chart;
use crate::core::command_stack::CommandStack;
use crate::drawings::types::DrawingHit;
use crate::engine::interaction::coords::{pointer_xy, time_price_at, zone_at, TimePrice};
use crate::engine::interaction::drawing::{cancel_text_edit, cancel_text_editing, commit_text_edit, TextEdit};
use crate::engine::interaction::hit_test::hit_test_at;
use crate::engine::interaction::hover::{leave_hover, track_crosshair, update_hover};
use crate::engine::interaction::keyboard::{FocusRing, KeyboardFocus};
use crate::engine::interaction::registry::first_handled;
use crate::engine::interaction::session::DragTracker;
use crate::engine::interaction::tooltip::{hide_canvas_tooltip, CanvasTooltip};
use crate::engine::interaction::touch::TouchGestures;
use crate::engine::interaction::types::{
    Cursor, KeyEvent, PointerDownResult, PointerEvent, PointerInput, PointerType, WheelEvent,
};
use crate::engine::paint::view::{Crosshair, ScreenPoint};

/// The gesture coordinator's state.
#[derive(Debug, Default)]
pub struct GestureController {
    pub(crate) drag: DragTracker,
    pub(crate) touch: TouchGestures,
    pub(crate) focus: KeyboardFocus,
    /// The part of the hovered drawing the last hit test found (hitTest.ts's `parts`).
    pub(crate) hover_part: Option<DrawingHit>,
    /// The canvas tooltip to show (tooltip.ts's element).
    pub(crate) tooltip: Option<CanvasTooltip>,
    /// The inline text editor to show (drawing.ts's text editing session).
    pub(crate) text_edit: Option<TextEdit>,
    /// `canvas.style.cursor`.
    pub(crate) cursor: Cursor,
    /// When the last draft point was placed (drawing.ts's `lastDraftPointAt`).
    pub(crate) last_draft_point_at: Option<Instant>,
    /// Painted frames so far: a drawing drag fires one `move` per frame.
    pub(crate) frame: u64,
}

impl GestureController {
    pub fn new() -> GestureController {
        GestureController::default()
    }

    // ── state the host reads ──────────────────────────────────────────

    /// The cursor to show over the chart.
    pub fn cursor(&self) -> Cursor {
        self.cursor
    }

    /// The hover tooltip to show, if any.
    pub fn tooltip(&self) -> Option<&CanvasTooltip> {
        self.tooltip.as_ref()
    }

    /// The inline text editor to show, if any.
    pub fn text_edit(&self) -> Option<&TextEdit> {
        self.text_edit.as_ref()
    }

    /// The open editor, for the host to keep its `text` in sync while typing.
    pub fn text_edit_mut(&mut self) -> Option<&mut TextEdit> {
        self.text_edit.as_mut()
    }

    /// A drag is live, or a cancelled one still has pointers down.
    pub fn busy(&self) -> bool {
        self.drag.busy()
    }

    /// The live drag's kind (`pan`, `shape`, `priceScale`, `timeScale`, `trading`).
    pub fn drag_kind(&self) -> Option<&'static str> {
        self.drag.kind()
    }

    /// A two-finger pinch is in progress.
    pub fn pinching(&self) -> bool {
        self.touch.pinch.is_some()
    }

    /// When the pending touch long press fires; the host calls [`GestureController::poll`] then.
    pub fn long_press_deadline(&self) -> Option<Instant> {
        self.touch.long_press_deadline()
    }

    /// The keyboard focus ring to paint around the chart, if shown.
    pub fn focus_ring(chart: &Chart) -> Option<FocusRing> {
        chart.gestures.focus.ring(chart)
    }

    /// Whether a press asked the host to focus the chart since the last call.
    pub fn take_focus_request(&mut self) -> bool {
        self.focus.take_focus_request()
    }

    // ── helpers the TypeScript exposed ────────────────────────────────

    /// Client coordinates in canvas CSS pixels, for an element box `rect` in client pixels.
    pub fn pointer_xy(chart: &Chart, rect: Rect, client_x: f64, client_y: f64) -> ScreenPoint {
        pointer_xy(chart, rect, client_x, client_y)
    }

    pub fn time_price_at(chart: &Chart, x: f64, y: f64) -> TimePrice {
        time_price_at(chart, x, y)
    }

    fn input(chart: &Chart, pointer_type: PointerType, x: f64, y: f64) -> PointerInput {
        PointerInput { x, y, pointer_type, zone: zone_at(chart, x, y) }
    }

    // ── lifecycle ─────────────────────────────────────────────────────

    /// Teardown: drop a pending long press, roll back a live drag, hide the
    /// tooltip, discard the text editor and the focus ring.
    pub fn destroy(chart: &mut Chart) {
        chart.gestures.touch.clear_long_press();
        DragTracker::cancel(chart, false);
        hide_canvas_tooltip(chart);
        cancel_text_editing(chart);
        chart.gestures.focus.on_blur();
    }

    /// One frame was painted (the TypeScript's requestAnimationFrame tick).
    pub fn animation_frame(chart: &mut Chart) {
        chart.gestures.frame = chart.gestures.frame.wrapping_add(1);
    }

    /// The long-press timer: engages the touch crosshair once its deadline
    /// passed at `now`. Returns whether it fired.
    pub fn poll(chart: &mut Chart, now: Instant) -> bool {
        TouchGestures::poll(chart, now)
    }

    // ── input ─────────────────────────────────────────────────────────

    pub fn pointer_move(chart: &mut Chart, e: &PointerEvent) -> bool {
        let h = chart;
        let handled = h.gestures.drag.busy() || h.gestures.touch.pinch.is_some();
        let (x, y) = (e.x, e.y);
        let tracked = h.gestures.touch.track(e.pointer_id, x, y);
        if TouchGestures::update_pinch(h) {
            h.request_paint();
            return handled;
        }
        h.gestures.touch.track_move(x, y);
        if h.gestures.touch.crosshair && tracked {
            h.renderer.crosshair = Crosshair { x, y, active: true };
            h.request_paint();
            return handled;
        }
        let input = GestureController::input(h, e.pointer_type, x, y);
        let mouse = e.pointer_type == PointerType::Mouse;
        if mouse {
            track_crosshair(h, &input);
        }
        if h.gestures.drag.busy() {
            DragTracker::move_to(h, x, y);
        } else if mouse {
            update_hover(h, &input);
        }
        h.request_paint();
        handled
    }

    pub fn pointer_down(chart: &mut Chart, e: &PointerEvent) -> bool {
        let h = chart;
        h.renderer.last_pointer_type = e.pointer_type;
        if e.pointer_type == PointerType::Mouse && e.button != 0 {
            return false;
        }
        let point = ScreenPoint { x: e.x, y: e.y };
        h.gestures.focus.focus_from_pointer();
        hide_canvas_tooltip(h);
        h.gestures.touch.set_pointer(e.pointer_id, point);
        if h.gestures.touch.pointer_count() == 2 {
            // A second contact turns the interaction into a pinch. Roll back any
            // partially applied one-pointer drag first so shapes/orders and their
            // host callbacks cannot be left between lifecycle phases.
            DragTracker::cancel(h, false);
            TouchGestures::start_pinch(h);
            return true;
        }
        let input = GestureController::input(h, e.pointer_type, point.x, point.y);
        hit_test_at(h, input.x, input.y, input.zone, if e.pointer_type == PointerType::Mouse { 1. } else { 2. });
        TouchGestures::press(h, input.x, input.y, e.pointer_type);
        let result = first_handled(|handler| {
            handler.pointer_down.map(|pointer_down| pointer_down(h, &input)).filter(PointerDownResult::handled)
        });
        match result {
            Some(PointerDownResult::Session(session)) => {
                h.gestures.drag.start(session);
                true
            }
            Some(_) => true,
            None => false,
        }
    }

    pub fn pointer_up(chart: &mut Chart, e: &PointerEvent) -> bool {
        let touch = &mut chart.gestures.touch;
        touch.remove_pointer(e.pointer_id);
        touch.clear_long_press();
        if touch.pinch.is_some() && touch.pointer_count() < 2 {
            touch.pinch = None;
            chart.gestures.drag.drop_session();
        }
        if chart.gestures.touch.pointer_count() == 0 {
            DragTracker::end(chart);
            chart.gestures.touch.crosshair = false;
        }
        true
    }

    pub fn pointer_cancel(chart: &mut Chart, _e: &PointerEvent) -> bool {
        TouchGestures::reset(chart);
        DragTracker::cancel(chart, false);
        chart.request_paint();
        true
    }

    pub fn pointer_leave(chart: &mut Chart, e: &PointerEvent) -> bool {
        if e.pointer_type != PointerType::Mouse {
            return false;
        }
        let dragging = chart.gestures.drag.busy();
        leave_hover(chart, dragging);
        true
    }

    pub fn wheel(chart: &mut Chart, e: &WheelEvent) -> bool {
        let input = GestureController::input(chart, PointerType::Mouse, e.x, e.y);
        first_handled(|handler| handler.wheel.filter(|wheel| wheel(chart, &input, e)).map(|_| ())).is_some()
    }

    pub fn dbl_click(chart: &mut Chart, e: &PointerEvent) -> bool {
        let input = GestureController::input(chart, PointerType::Mouse, e.x, e.y);
        hit_test_at(chart, input.x, input.y, input.zone, 1.);
        first_handled(|handler| handler.dbl_click.filter(|dbl_click| dbl_click(chart, &input)).map(|_| ())).is_some()
    }

    /// A key press: Escape first cancels a live drag (the window listener of
    /// session.ts), then the focused chart's handlers run, then the undo
    /// shortcuts the widget listened for on the same canvas.
    pub fn key_down(chart: &mut Chart, e: &KeyEvent) -> bool {
        if DragTracker::on_key(chart, e) {
            return true;
        }
        let handled = KeyboardFocus::dispatch(chart, e);
        undo_shortcut(chart, e) || handled
    }

    pub fn focus(chart: &mut Chart) {
        chart.gestures.focus.on_focus();
    }

    pub fn blur(chart: &mut Chart) {
        chart.gestures.focus.on_blur();
    }

    // ── the inline text editor ────────────────────────────────────────

    /// The host's editor committed `text` (Enter, or focus moved away).
    pub fn commit_text_edit(chart: &mut Chart, text: &str) {
        commit_text_edit(chart, text);
    }

    /// The host's editor was cancelled (Escape).
    pub fn cancel_text_edit(chart: &mut Chart) {
        cancel_text_edit(chart);
    }
}

/// Ctrl/Cmd+Z undoes, Ctrl/Cmd+Shift+Z and Ctrl/Cmd+Y redo: the canvas
/// `keydown` listener of raze-charts' `core/widget/ActionController.ts`
/// (the widget is not ported; its listener sat on the same canvas).
fn undo_shortcut(chart: &mut Chart, e: &KeyEvent) -> bool {
    if !(e.ctrl || e.meta) {
        return false;
    }
    let key = e.key.to_lowercase();
    if key != "z" && key != "y" {
        return false;
    }
    // A step that fails stays on its list, as the TypeScript's throw left it.
    let _ = if key == "z" && !e.shift {
        CommandStack::undo_within(chart, |c| &mut c.commands)
    } else {
        CommandStack::redo_within(chart, |c| &mut c.commands)
    };
    chart.request_paint();
    true
}

/// The upstream `tests/interaction.mjs` (and the coordinator part of
/// `tests/split-parity.mjs` and `tests/drawing-events.mjs`), driven through
/// the controller's entry points on a real chart.
///
/// Plot: x 0..500, y 0..300, price = 300 - y. Bars are one minute apart. The
/// painted hit lists are filled by hand ([`repaint_hits`]) as the tests'
/// fake host did. The announcements the TypeScript asserted on are dropped:
/// those cases assert the state the announcement described instead.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::context::tests::context;
    use crate::core::context::{
        ChartEvent, ChartOptions, DrawingTool, IndexRange, PriceRange, ScaleChangeReason, ScaleModePatch,
        TimeScaleOptions, ViewportChangeReason,
    };
    use crate::core::shape_store::ShapeCreateInput;
    use crate::engine::interaction::types::DeltaMode;
    use crate::engine::paint::view::{ShapeHit, ShapeHitKind, TimescaleMarkHit};
    use crate::engine::plot_scale::y_for_price;
    use crate::types::{Bar, ShapePoint, TimescaleMark};

    const T0: f64 = 1_700_000_040.;

    fn near(actual: f64, expected: f64, epsilon: f64) -> bool {
        (actual - expected).abs() <= epsilon
    }

    fn make_bars(count: usize) -> Vec<Bar> {
        (0..count)
            .map(|i| {
                let i = i as f64;
                Bar {
                    time: (T0 + i * 60.) * 1000.,
                    open: 100. + i,
                    high: 110. + i,
                    low: 90. + i,
                    close: 105. + i,
                    volume: Some(1.),
                }
            })
            .collect()
    }

    struct Host {
        bars: usize,
        range: IndexRange,
        options: ChartOptions,
        magnet: bool,
    }

    impl Default for Host {
        fn default() -> Host {
            Host { bars: 300, range: IndexRange { from: 200., to: 300. }, options: ChartOptions::default(), magnet: false }
        }
    }

    fn range(from: f64, to: f64) -> IndexRange {
        IndexRange { from, to }
    }

    fn make_host(host: Host) -> Chart {
        let mut ctx = context();
        ctx.options = host.options;
        ctx.bars = make_bars(host.bars);
        ctx.magnet = host.magnet;
        ctx.stay_in_drawing_mode = false;
        ctx.theme.scale_text = "#fff".into();
        ctx.theme.drawing_default = Some("#123456".into());
        ctx.visible_range = host.range;
        let mut c = Chart::new(ctx);
        let r = &mut c.renderer;
        r.css_width = 640.;
        r.css_height = 360.;
        // The fit view spans css_width - price_axis_w: the 500 px plot.
        r.price_axis_w = 140.;
        r.plot_l = 0.;
        r.plot_t = 0.;
        r.plot_w = 500.;
        r.plot_h = 300.;
        r.price_min = 0.;
        r.price_max = 300.;
        c.context.take_events();
        c
    }

    fn span(c: &Chart) -> f64 {
        c.context.visible_range.to - c.context.visible_range.from
    }

    fn mouse(x: f64, y: f64) -> PointerEvent {
        PointerEvent { x, y, pointer_id: 1, pointer_type: PointerType::Mouse, buttons: 1, ..Default::default() }
    }

    fn finger(id: i64, x: f64, y: f64) -> PointerEvent {
        PointerEvent { x, y, pointer_id: id, pointer_type: PointerType::Touch, buttons: 1, ..Default::default() }
    }

    fn down(c: &mut Chart, x: f64, y: f64) -> bool {
        GestureController::pointer_down(c, &mouse(x, y))
    }

    fn mv(c: &mut Chart, x: f64, y: f64) -> bool {
        GestureController::pointer_move(c, &mouse(x, y))
    }

    fn up(c: &mut Chart, x: f64, y: f64) -> bool {
        GestureController::pointer_up(c, &mouse(x, y))
    }

    fn click(c: &mut Chart, x: f64, y: f64) {
        down(c, x, y);
        up(c, x, y);
    }

    fn drag(c: &mut Chart, from: (f64, f64), to: (f64, f64), steps: &[(f64, f64)]) {
        down(c, from.0, from.1);
        for &(x, y) in steps {
            mv(c, x, y);
        }
        mv(c, to.0, to.1);
        up(c, to.0, to.1);
    }

    fn wheel_at(c: &mut Chart, delta_y: f64, x: f64, ctrl: bool) -> bool {
        let e = WheelEvent { x, y: 150., delta_y, delta_mode: DeltaMode::Pixel, ctrl, ..Default::default() };
        GestureController::wheel(c, &e)
    }

    fn wheel(c: &mut Chart, delta_y: f64) -> bool {
        wheel_at(c, delta_y, 250., false)
    }

    fn key(c: &mut Chart, key: &str) -> bool {
        GestureController::key_down(c, &KeyEvent::key(key))
    }

    fn dbl_click(c: &mut Chart, x: f64, y: f64) -> bool {
        GestureController::dbl_click(c, &mouse(x, y))
    }

    /// Bar centres (index i visible when from - 0.5 <= i <= to - 0.5) inside the data.
    fn visible_bars(c: &Chart) -> i64 {
        let IndexRange { from, to } = c.context.visible_range;
        let first = 0_f64.max((from - 0.5).ceil());
        let last = (c.context.bars.len() as f64 - 1.).min((to - 0.5).floor());
        0_i64.max((last - first + 1.) as i64)
    }

    /// The drawing events queued since the last call: (id, type).
    fn drawing_events(c: &mut Chart) -> Vec<(String, String)> {
        c.context
            .take_events()
            .into_iter()
            .filter_map(|event| match event {
                ChartEvent::Drawing { id, event } => Some((id, event)),
                _ => None,
            })
            .collect()
    }

    fn fitted(events: &[ChartEvent]) -> bool {
        events
            .iter()
            .any(|event| matches!(event, ChartEvent::RangeChanged(change) if change.reason == ViewportChangeReason::Fit))
    }

    /// What a frame publishes: every drawing as a hit target at y 150, in paint order.
    fn repaint_hits(c: &mut Chart) {
        c.renderer.shape_screen = c
            .shapes
            .list()
            .into_iter()
            .map(|shape| ShapeHit { shape: shape.clone(), y: 150., hit: ShapeHitKind::Body, z: None, hit_test: None })
            .collect();
    }

    /// Trend line from bar 220 @ 100 to bar 260 @ 200: screen (102.5, 200) -> (302.5, 100).
    fn trend_points() -> Vec<ShapePoint> {
        vec![
            ShapePoint { time: T0 + 220. * 60., price: Some(100.) },
            ShapePoint { time: T0 + 260. * 60., price: Some(200.) },
        ]
    }

    fn with_trend(c: &mut Chart) -> String {
        let options = ShapeCreateInput { shape: Some("trend_line".into()), ..Default::default() };
        let id = c.shapes.create_points(&mut c.context, &mut c.commands, &trend_points(), &options).expect("a trend line");
        repaint_hits(c);
        id
    }

    fn points(c: &Chart, id: &str) -> Vec<ShapePoint> {
        c.shapes.get(id).map(|shape| shape.points.clone()).unwrap_or_default()
    }

    // ── ui-wheel-zoom-delta / perf-wheel-delta-normalization ───────────────

    #[test]
    fn trackpad_deltas_zoom_gently() {
        let mut h = make_host(Host::default());
        let before = span(&h);
        for _ in 0..20 {
            wheel(&mut h, 1.);
        }
        assert!(span(&h) / before - 1. < 0.25 && span(&h) > before, "20 one-pixel trackpad deltas change the span by under 25%");
        let mut h = make_host(Host::default());
        let before = span(&h);
        for _ in 0..20 {
            wheel(&mut h, 2.);
        }
        assert!(span(&h) / before <= 1.5, "40 px of pixel-mode deltas change the span by at most 1.5x");
    }

    #[test]
    fn a_mouse_notch_zooms_eleven_percent_each_way() {
        let mut h = make_host(Host::default());
        let before = span(&h);
        let handled = wheel(&mut h, 100.);
        let growth = span(&h) / before - 1.;
        assert!(handled && (0.1..=0.12).contains(&growth), "one 100 px mouse notch zooms out by 10-12% ({growth})");
        let back = span(&h);
        wheel(&mut h, -100.);
        assert!(near(span(&h), back / 1.11, 1e-6), "the opposite notch zooms back in by the same factor");
    }

    #[test]
    fn ctrl_wheel_pinch_zooms_around_the_cursor() {
        let mut h = make_host(Host { range: range(100., 200.), ..Default::default() });
        let pivot_before = h.context.visible_range.from + 400. / 5. - 0.5;
        wheel_at(&mut h, -30., 400., true);
        let s = span(&h);
        let pivot_after = h.context.visible_range.from + 400. / (500. / s) - 0.5;
        assert!(s < 100. && near(pivot_before, pivot_after, 1e-9), "ctrl+wheel pinch zooms around the cursor");
    }

    // ── perf-zoom-limits-consistency / series-zoom-out-snaps-in ────────────

    #[test]
    fn zooming_out_never_shrinks_a_span_above_the_limit() {
        for bars in [1_500_usize, 100_000] {
            let mut h = make_host(Host { bars, range: range(0., bars as f64 - 1.), ..Default::default() });
            let all = span(&h);
            wheel(&mut h, 100.);
            assert!(span(&h) >= all, "a zoom-out wheel after ALL on {bars} bars never shrinks the span");
            let before = h.context.visible_range;
            assert!(key(&mut h, "-"));
            assert!(span(&h) >= all && h.context.visible_range == before, "the - key at the limit keeps the span");
            down(&mut h, 250., 350.);
            mv(&mut h, 150., 350.);
            up(&mut h, 150., 350.);
            assert!(span(&h) >= all, "a zoom-out time-axis drag never shrinks the span either");
            wheel(&mut h, -100.);
            assert!(span(&h) < all, "zooming in from ALL still narrows the view");
        }
    }

    #[test]
    fn wheel_out_stops_at_the_min_bar_spacing() {
        let mut h = make_host(Host::default());
        for _ in 0..200 {
            wheel(&mut h, 100.);
        }
        assert!(near(span(&h), 500. / 1.5, 1e-6), "repeated wheel-out stops at plotW / min bar spacing");
        let options = ChartOptions {
            time_scale: Some(TimeScaleOptions { min_bar_spacing: Some(5.), ..Default::default() }),
            ..Default::default()
        };
        let mut custom = make_host(Host { options, ..Default::default() });
        for _ in 0..200 {
            wheel(&mut custom, 100.);
        }
        assert!(near(span(&custom), 100., 1e-6), "time_scale.min_bar_spacing sets the zoom-out limit");
    }

    // ── perf-pan-bounds / series-pan-unbounded ─────────────────────────────

    #[test]
    fn dragging_keeps_three_bars_in_the_plot() {
        let mut h = make_host(Host::default());
        drag(&mut h, (50., 150.), (490., 150.), &[(250., 150.)]);
        for _ in 0..10 {
            drag(&mut h, (10., 150.), (490., 150.), &[]);
        }
        assert!(visible_bars(&h) >= 3 && h.context.visible_range.to >= 2.5, "dragging 10 widths into the past keeps at least 3 bars in the plot");
        for _ in 0..12 {
            drag(&mut h, (490., 150.), (10., 150.), &[]);
        }
        assert!(visible_bars(&h) >= 3 && h.context.visible_range.from <= 297.5, "dragging 10 widths into the future keeps at least 3 bars in the plot");
        let pinned = h.context.visible_range;
        drag(&mut h, (490., 150.), (10., 150.), &[]);
        assert_eq!(h.context.visible_range.from, pinned.from, "further drags into empty space are held at the bound");
        drag(&mut h, (10., 150.), (60., 150.), &[]);
        assert!(h.context.visible_range.from < pinned.from, "dragging back toward the data moves immediately");
    }

    #[test]
    fn keyboard_panning_obeys_the_same_bound() {
        let mut h = make_host(Host::default());
        let mut before = h.context.visible_range;
        for _ in 0..100 {
            before = h.context.visible_range;
            assert!(key(&mut h, "ArrowRight"));
        }
        assert!(visible_bars(&h) >= 3 && h.context.visible_range == before, "keyboard panning obeys the same bound and reaches the end");
        for _ in 0..200 {
            before = h.context.visible_range;
            key(&mut h, "ArrowLeft");
        }
        assert!(visible_bars(&h) >= 3 && h.context.visible_range == before, "keyboard panning stops at the start of the data");
    }

    #[test]
    fn pinch_zoom_obeys_the_pan_bound() {
        let mut h = make_host(Host { range: range(250., 350.), ..Default::default() });
        GestureController::pointer_down(&mut h, &finger(2, 200., 150.));
        GestureController::pointer_down(&mut h, &finger(3, 300., 150.));
        for i in 1..=8 {
            GestureController::pointer_move(&mut h, &finger(3, 300. - f64::from(i) * 12., 150.));
        }
        GestureController::pointer_up(&mut h, &finger(2, 200., 150.));
        GestureController::pointer_up(&mut h, &finger(3, 204., 150.));
        assert!(visible_bars(&h) >= 3, "pinch zoom obeys the pan bound");
    }

    #[test]
    fn fixed_edges_leave_no_empty_space() {
        let fixed = |left: bool| ChartOptions {
            time_scale: Some(TimeScaleOptions {
                fix_left_edge: left.then_some(true),
                fix_right_edge: (!left).then_some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        let mut right = make_host(Host { options: fixed(false), ..Default::default() });
        drag(&mut right, (400., 150.), (100., 150.), &[]);
        assert!(right.context.visible_range.to <= 300. + 1e-9, "time_scale.fix_right_edge leaves no empty space after the last bar");
        let mut left = make_host(Host { range: range(10., 110.), options: fixed(true), ..Default::default() });
        drag(&mut left, (100., 150.), (400., 150.), &[]);
        assert!(left.context.visible_range.from >= -1e-9, "time_scale.fix_left_edge leaves no empty space before the first bar");
        let mut zoomed = make_host(Host { range: range(0., 100.), options: fixed(true), ..Default::default() });
        wheel(&mut zoomed, 100.);
        assert!(zoomed.context.visible_range.from >= -1e-9, "zooming out obeys the fixed left edge");
    }

    // ── Drawings: hit order, anchor vs body, slop, events, undo, Escape ───

    #[test]
    fn overlapping_drawings_select_the_top_one_and_delete_removes_it() {
        let mut h = make_host(Host::default());
        let red = with_trend(&mut h);
        let blue = with_trend(&mut h);
        click(&mut h, 202.5, 150.);
        assert_eq!(h.context.selected_shape_id.as_deref(), Some(blue.as_str()), "overlapping drawings select the one painted on top");
        assert!(key(&mut h, "Delete"));
        assert!(h.shapes.get(&blue).is_none() && h.shapes.get(&red).is_some(), "Delete removes the visible (top) drawing");
    }

    #[test]
    fn a_click_inside_the_slop_changes_nothing_and_fires_click() {
        let mut h = make_host(Host::default());
        let id = with_trend(&mut h);
        let before = points(&h, &id);
        let undo = h.commands.undo_depth();
        h.context.take_events();
        drag(&mut h, (202.5, 150.), (204., 151.), &[]);
        assert!(points(&h, &id) == before && h.commands.undo_depth() == undo, "a click with under 2px of jitter leaves the points identical and adds no undo entry");
        assert!(drawing_events(&mut h).contains(&(id, "click".into())), "clicking a drawing fires drawing_event 'click'");
    }

    #[test]
    fn a_body_drag_shifts_every_anchor_and_commits_once() {
        let mut h = make_host(Host::default());
        let id = with_trend(&mut h);
        let start = points(&h, &id);
        let undo = h.commands.undo_depth();
        h.context.take_events();
        drag(&mut h, (202.5, 150.), (262.5, 210.), &[(220., 160.), (240., 190.)]);
        let now = points(&h, &id);
        let dt: Vec<f64> = now.iter().zip(&start).map(|(p, s)| p.time - s.time).collect();
        let dp: Vec<f64> = now.iter().zip(&start).map(|(p, s)| p.price.unwrap() - s.price.unwrap()).collect();
        assert!(
            dt == [12. * 60., 12. * 60.] && near(dp[0], -60., 1e-9) && near(dp[1], -60., 1e-9),
            "a body drag 60px right and 60px down shifts every anchor by the same bars and price ({dt:?}, {dp:?})"
        );
        assert_eq!(h.commands.undo_depth(), undo + 1, "a body drag adds exactly one undo entry");
        let types: Vec<String> = drawing_events(&mut h).into_iter().map(|(_, t)| t).collect();
        assert_eq!(types.join(","), "move,points_changed", "drag moves are throttled to one 'move' per frame, then one 'points_changed'");
        GestureController::animation_frame(&mut h);
        repaint_hits(&mut h);
        drag(&mut h, (262.5, 210.), (300., 220.), &[(280., 215.)]);
        GestureController::animation_frame(&mut h);
        repaint_hits(&mut h);
        drag(&mut h, (300., 220.), (320., 230.), &[(310., 225.)]);
        let moves = drawing_events(&mut h).into_iter().filter(|(_, t)| t == "move").count();
        assert!(moves == 2 && h.context.selected_shape_id.as_deref() == Some(id.as_str()), "every new frame may carry one more 'move'");
    }

    #[test]
    fn dragging_an_anchor_moves_only_that_anchor() {
        let mut h = make_host(Host::default());
        let id = with_trend(&mut h);
        let second = points(&h, &id)[1];
        drag(&mut h, (102.5, 200.), (152.5, 150.), &[]);
        let now = points(&h, &id);
        assert!(now[0].time == T0 + 230. * 60. && near(now[0].price.unwrap(), 150., 1e-9), "dragging an anchor handle moves only that anchor");
        assert_eq!(now[1], second, "the other anchor stays put");
    }

    #[test]
    fn escape_mid_drag_restores_the_points_and_ignores_later_moves() {
        let mut h = make_host(Host::default());
        let id = with_trend(&mut h);
        let before = points(&h, &id);
        let undo = h.commands.undo_depth();
        h.context.take_events();
        down(&mut h, 202.5, 150.);
        mv(&mut h, 240., 190.);
        assert!(points(&h, &id) != before, "the drag is live before Escape");
        assert!(key(&mut h, "Escape") && points(&h, &id) == before, "Escape mid-drag restores the captured points");
        mv(&mut h, 300., 250.);
        up(&mut h, 300., 250.);
        let types: Vec<String> = drawing_events(&mut h).into_iter().map(|(_, t)| t).collect();
        assert!(
            points(&h, &id) == before && h.commands.undo_depth() == undo && !types.contains(&"points_changed".to_string()),
            "moves after Escape are ignored and release commits nothing (no points_changed, no undo entry)"
        );
        assert!(h.context.selected_shape_id.is_some(), "Escape cancels the drag and does not also clear the selection");
    }

    #[test]
    fn escape_during_an_unmoved_press_keeps_its_normal_meaning() {
        // A held press that never left the slop has nothing to roll back: Escape keeps its normal meaning.
        let mut h = make_host(Host::default());
        let id = with_trend(&mut h);
        let before = points(&h, &id);
        let undo = h.commands.undo_depth();
        h.context.take_events();
        down(&mut h, 202.5, 150.);
        mv(&mut h, 203.5, 151.);
        assert_eq!(h.context.selected_shape_id.as_deref(), Some(id.as_str()), "pressing a drawing selects it");
        GestureController::focus(&mut h);
        key(&mut h, "Escape");
        assert!(h.context.selected_shape_id.is_none(), "Escape during an unmoved press still clears the selection as usual");
        mv(&mut h, 262.5, 210.);
        up(&mut h, 262.5, 210.);
        let types = drawing_events(&mut h);
        assert!(
            points(&h, &id) == before && h.commands.undo_depth() == undo && types.is_empty(),
            "after Escape the press is dropped: later moves drag nothing and release fires no click, change or undo entry"
        );

        let mut pan = make_host(Host { range: range(100., 200.), ..Default::default() });
        down(&mut pan, 100., 150.);
        GestureController::focus(&mut pan);
        key(&mut pan, "Escape");
        mv(&mut pan, 300., 150.);
        up(&mut pan, 300., 150.);
        assert_eq!(pan.context.visible_range.from, 100., "Escape before an empty-plot press moves cancels nothing, and later moves do not pan");
    }

    #[test]
    fn escape_cancels_a_pan_too() {
        let mut h = make_host(Host { range: range(100., 200.), ..Default::default() });
        down(&mut h, 100., 150.);
        mv(&mut h, 200., 150.);
        assert!(key(&mut h, "Escape"));
        assert_eq!(h.context.visible_range.from, 100., "Escape cancels a pan too, restoring the start range");
        mv(&mut h, 300., 150.);
        assert_eq!(h.context.visible_range.from, 100., "the cancelled pan ignores later moves");
        up(&mut h, 300., 150.);
        assert!(!h.gestures.busy());
    }

    // ── draw-magnet-time-snap ──────────────────────────────────────────────

    #[test]
    fn the_magnet_snaps_to_the_bar_time_and_nearest_ohlc() {
        let mut h = make_host(Host { magnet: true, ..Default::default() });
        h.context.drawing_tool = DrawingTool::TrendLine;
        // Price window 200..500 puts bar 220 (o320 h330 l310 c325) on screen: y = 500 - price.
        // x 103 is logical index 220.1; y 172 is price 328, nearest to the high.
        let bar = h.context.bars[220];
        h.renderer.price_min = 200.;
        h.renderer.price_max = 500.;
        click(&mut h, 103., 172.);
        let point = h.renderer.draft.as_ref().unwrap().points[0];
        assert!(point.time == bar.time / 1000. && point.price == Some(bar.high), "with the magnet on, the anchor takes the snapped bar's time and nearest OHLC price");
    }

    #[test]
    fn the_magnet_does_not_reach_into_empty_space() {
        // The magnet only works over bars: in the right offset an anchor keeps the
        // extrapolated bar time and the raw price, so lines can project into the future.
        let mut h = make_host(Host { magnet: true, range: range(250., 350.), ..Default::default() });
        let id = with_trend(&mut h);
        let last = *h.context.bars.last().unwrap();
        // Anchor 2 (bar 260 @ 200) sits at x = (260.5 - 250) * 5 = 52.5, y = 300 - 200 = 100.
        // x = 450 is logical index 250 + 90 - 0.5 = 339.5, forty bars past the last one.
        drag(&mut h, (52.5, 100.), (450., 100.), &[]);
        let p = points(&h, &id)[1];
        assert_eq!((p.time - T0) / 60., 340., "with the magnet on, an anchor dragged past the last bar keeps its future bar time");
        let price = p.price.unwrap();
        assert!(price == 200. && ![last.open, last.high, last.low, last.close].contains(&price), "the magnet does not snap a future anchor's price to the last bar's OHLC");
        let mut early = make_host(Host { magnet: true, range: range(-50., 50.), ..Default::default() });
        early.context.drawing_tool = DrawingTool::TrendLine;
        // x = 102 is logical index -50 + 20.4 - 0.5 = -30.1: thirty bars before the first one.
        click(&mut early, 102., 123.);
        let point = early.renderer.draft.as_ref().unwrap().points[0];
        assert!((point.time - T0) / 60. == -30. && point.price == Some(177.), "before the first bar the magnet leaves the anchor on the extrapolated bar and the raw price");
    }

    #[test]
    fn anchors_snap_to_bar_centres_unless_free_placement() {
        let mut h = make_host(Host::default());
        h.context.drawing_tool = DrawingTool::TrendLine;
        click(&mut h, 104., 150.);
        assert_eq!(h.renderer.draft.as_ref().unwrap().points[0].time, T0 + 220. * 60., "without the magnet, anchors snap to bar centres by default");
        let options = ChartOptions { snap_drawings_to_bars: Some(false), ..Default::default() };
        let mut free = make_host(Host { options, ..Default::default() });
        free.context.drawing_tool = DrawingTool::TrendLine;
        click(&mut free, 104., 150.);
        let bars = (free.renderer.draft.as_ref().unwrap().points[0].time - T0) / 60.;
        assert!(bars.fract() != 0., "raze.snap_drawings_to_bars: false allows free placement ({bars})");
    }

    #[test]
    fn ui_created_drawings_use_the_theme_drawing_default() {
        let mut h = make_host(Host::default());
        h.context.drawing_tool = DrawingTool::TrendLine;
        drag(&mut h, (104., 150.), (104., 150.), &[]);
        drag(&mut h, (204., 120.), (204., 120.), &[]);
        let created = h.shapes.list().first().map(|shape| (*shape).clone()).expect("the trend line");
        assert_eq!(created.overrides.get("linecolor").and_then(|v| v.as_str()), Some("#123456"), "UI-created drawings use the theme's drawingDefault colour");
        assert_eq!(h.context.selected_shape_id.as_deref(), Some(created.id.as_str()), "the new drawing is selected");
        assert_eq!(h.context.drawing_tool, DrawingTool::Cursor, "and the tool returns to the cursor");
    }

    #[test]
    fn stay_in_drawing_mode_keeps_the_tool() {
        let mut h = make_host(Host::default());
        h.context.stay_in_drawing_mode = true;
        h.context.drawing_tool = DrawingTool::TrendLine;
        click(&mut h, 104., 150.);
        click(&mut h, 204., 120.);
        assert_eq!(h.shapes.list().len(), 1);
        assert_eq!(h.context.drawing_tool, DrawingTool::TrendLine, "stay-in-drawing-mode keeps the tool armed");
        assert!(key(&mut h, "Escape") && h.context.drawing_tool == DrawingTool::Cursor, "Escape returns to the cursor");
    }

    #[test]
    fn ctrl_z_undoes_and_ctrl_shift_z_redoes() {
        let mut h = make_host(Host::default());
        let id = with_trend(&mut h);
        let undo = |ctrl: bool, shift: bool, key: &str| KeyEvent { key: key.into(), ctrl, shift, ..Default::default() };
        assert!(GestureController::key_down(&mut h, &undo(true, false, "z")) && h.shapes.get(&id).is_none(), "Ctrl+Z undoes the creation");
        assert!(GestureController::key_down(&mut h, &undo(true, true, "Z")) && h.shapes.get(&id).is_some(), "Ctrl+Shift+Z redoes it");
        assert!(GestureController::key_down(&mut h, &undo(true, false, "z")) && h.shapes.get(&id).is_none());
        assert!(GestureController::key_down(&mut h, &undo(true, false, "y")) && h.shapes.get(&id).is_some(), "Ctrl+Y redoes too");
        assert!(!GestureController::key_down(&mut h, &undo(false, false, "z")), "a plain z is not a shortcut");
    }

    // ── draw-dblclick-fits-content ─────────────────────────────────────────

    #[test]
    fn double_clicking_a_drawing_selects_it_instead_of_refitting() {
        let mut h = make_host(Host { range: range(150., 250.), ..Default::default() });
        let id = with_trend(&mut h);
        h.context.set_scale_mode(
            ScaleModePatch { price_range: Some(Some(PriceRange { min: 10., max: 290. })), ..Default::default() },
            ScaleChangeReason::Api,
        );
        let before = h.context.visible_range;
        h.context.take_events();
        let mid_x = (240. - 150. + 0.5) * 5.; // bar 240, halfway along the line in this view
        dbl_click(&mut h, mid_x, 150.);
        assert!(
            h.context.visible_range == before && !h.context.auto_scale_price && h.context.price_range.map(|r| r.min) == Some(10.),
            "double-clicking a drawing leaves the visible range, price range and autoscale unchanged"
        );
        assert!(!fitted(&h.context.take_events()) && h.context.selected_shape_id.as_deref() == Some(id.as_str()), "double-clicking a drawing selects it instead of refitting");
        dbl_click(&mut h, 20., 20.);
        assert!(fitted(&h.context.take_events()) && h.context.auto_scale_price, "double-clicking empty plot still resets scaling and fits");
    }

    #[test]
    fn the_double_click_of_drafting_clicks_does_not_refit() {
        let mut h = make_host(Host::default());
        h.context.drawing_tool = DrawingTool::TrendLine;
        drag(&mut h, (104., 150.), (104., 150.), &[]);
        drag(&mut h, (204., 120.), (204., 120.), &[]);
        h.context.take_events();
        assert!(dbl_click(&mut h, 204., 120.));
        assert!(!fitted(&h.context.take_events()), "the double-click formed by drafting clicks does not refit the chart");
    }

    // ── Inline text editor (ui-text-tool-inline-editor / draw-inline-text-editing) ──

    #[test]
    fn the_text_tool_places_edits_and_re_edits_a_label() {
        let mut h = make_host(Host::default());
        h.context.drawing_tool = DrawingTool::Text;
        click(&mut h, 104., 150.);
        let edit = h.gestures.text_edit().cloned().expect("clicking with the Text tool opens the editor at the click point");
        assert!(edit.shape_id.is_none() && edit.text.is_empty());
        // The text drawing's label box has its top-left corner at the anchor and its
        // text 4px inside; the editor's text (1px border, 5px/2px padding) lines up with it.
        let rect = edit.editor_rect(40., Some(640.));
        assert!(rect.x == 100.5 && (rect.y - 151.).abs() < 1., "the editor's text sits where the painted label's text starts, at the bar-snapped anchor ({rect:?})");
        let undo = h.commands.undo_depth();
        GestureController::commit_text_edit(&mut h, "Hi");
        let text = h.shapes.list().into_iter().find(|shape| shape.shape == "text").cloned().expect("typing Hi then Enter creates the text drawing");
        assert!(text.text == "Hi" && text.points[0].time == T0 + 220. * 60. && h.gestures.text_edit().is_none(), "typing Hi then Enter creates the text drawing");
        assert!(h.commands.undo_depth() == undo + 1 && h.context.drawing_tool == DrawingTool::Cursor, "creating the label is one undo step and returns to the cursor tool");

        repaint_hits(&mut h);
        dbl_click(&mut h, 104., 150.);
        let reopened = h.gestures.text_edit().cloned().expect("double-clicking the text drawing re-opens the editor");
        assert!(reopened.text == "Hi" && reopened.shape_id.as_deref() == Some(text.id.as_str()), "double-clicking the text drawing re-opens the editor with its text");
        h.context.take_events();
        GestureController::commit_text_edit(&mut h, "Hello");
        assert!(h.shapes.get(&text.id).unwrap().text == "Hello" && h.commands.undo_depth() == undo + 2, "re-editing commits the new text as one undo step");
        assert!(drawing_events(&mut h).iter().any(|(_, t)| t == "properties_changed"), "re-editing fires properties_changed");
        CommandStack::undo_within(&mut h, |c| &mut c.commands).unwrap();
        assert_eq!(h.shapes.get(&text.id).unwrap().text, "Hi", "undo restores the previous text");

        repaint_hits(&mut h);
        dbl_click(&mut h, 104., 150.);
        h.gestures.text_edit_mut().expect("re-opened").text = "Blur".into();
        // Opening another editor commits the open one, as focus leaving it does.
        dbl_click(&mut h, 104., 150.);
        assert_eq!(h.shapes.get(&text.id).unwrap().text, "Blur", "moving on to another edit commits the open one");
        GestureController::cancel_text_edit(&mut h);
        assert!(h.gestures.text_edit().is_none() && h.shapes.get(&text.id).unwrap().text == "Blur", "cancelling a re-edit changes nothing");
    }

    #[test]
    fn escape_or_blank_text_creates_no_label() {
        let mut h = make_host(Host::default());
        h.context.drawing_tool = DrawingTool::Text;
        click(&mut h, 104., 150.);
        assert!(h.gestures.text_edit().is_some());
        GestureController::cancel_text_edit(&mut h);
        assert!(h.gestures.text_edit().is_none() && h.shapes.list().is_empty(), "Escape cancels a new label without creating it");
        assert_eq!(h.context.drawing_tool, DrawingTool::Cursor, "cancelling returns to the cursor tool");
        h.context.drawing_tool = DrawingTool::Text;
        click(&mut h, 104., 150.);
        GestureController::commit_text_edit(&mut h, "   ");
        assert!(h.shapes.list().is_empty(), "committing an empty label creates nothing");
    }

    #[test]
    fn destroying_the_chart_mid_edit_discards_the_editor() {
        // Teardown mid-edit: an open editor is discarded without creating anything.
        let mut h = make_host(Host::default());
        h.context.drawing_tool = DrawingTool::Text;
        click(&mut h, 104., 150.);
        assert!(h.gestures.text_edit().is_some());
        GestureController::destroy(&mut h);
        GestureController::commit_text_edit(&mut h, "Unsaved");
        assert!(h.gestures.text_edit().is_none() && h.shapes.list().is_empty(), "destroying the chart with the text editor open removes it without creating a drawing");
        assert_eq!(h.context.drawing_tool, DrawingTool::Text, "a destroyed chart's editor does not reset the tool");
    }

    // ── Timescale-mark tooltip ────────────────────────────────────────────

    #[test]
    fn hovering_a_timescale_mark_shows_its_tooltip() {
        let mut h = make_host(Host::default());
        let mark = TimescaleMark {
            id: "1".into(),
            time: T0 + 250. * 60.,
            color: "red".into(),
            label: "E".into(),
            tooltip: vec!["Earnings".into(), "Q3 beat".into()],
        };
        h.renderer.timescale_mark_screen.push(TimescaleMarkHit { mark: mark.clone(), x: 250., y: 345., r: 7. });
        mv(&mut h, 252., 344.);
        let tip = h.gestures.tooltip().cloned();
        assert!(h.renderer.hover_timescale_mark.as_ref() == Some(&mark) && tip.as_ref().map(|t| t.text.as_str()) == Some("Earnings\nQ3 beat"), "hovering a timescale mark shows its tooltip lines");
        assert!(tip.is_some_and(|t| t.x == 250. && t.y == 338.) && h.gestures.cursor() == Cursor::Pointer, "the tooltip sits on the badge and the badge shows a pointer cursor");
        mv(&mut h, 100., 100.);
        assert!(h.gestures.tooltip().is_none() && h.renderer.hover_timescale_mark.is_none(), "moving off the badge hides the tooltip");
        mv(&mut h, 250., 345.);
        assert!(h.gestures.tooltip().is_some());
        GestureController::pointer_leave(&mut h, &mouse(250., 345.));
        assert!(h.gestures.tooltip().is_none() && h.gestures.cursor() == Cursor::Default, "leaving the canvas hides the tooltip");
    }

    // ── Published hit tests (drawing-tools.mjs) ───────────────────────────

    #[test]
    fn a_published_hit_test_picks_the_anchor_and_the_drag_is_one_undo_step() {
        let mut h = make_host(Host::default());
        let id = with_trend(&mut h);
        // The painter's exact hit test: the second handle at (302.5, 100).
        h.renderer.shape_screen[0].hit_test = Some(Box::new(|p: ScreenPoint, tolerance: f64| {
            ((p.x - 302.5).hypot(p.y - 100.) <= tolerance + 2.).then_some(crate::drawings::types::DrawingHit::Anchor { index: 1, cursor: None })
        }));
        let zone = zone_at(&h, 302.5, 100.);
        hit_test_at(&mut h, 302.5, 100., zone, 1.);
        assert!(
            h.renderer.hover_shape_id.as_deref() == Some(id.as_str())
                && crate::engine::interaction::hit_test::hovered_shape_part(&h).and_then(|part| part.anchor_index()) == Some(1),
            "hovering the handle hits that anchor through the published hitTest"
        );
        let before = points(&h, &id);
        drag(&mut h, (302.5, 100.), (352.5, 80.), &[]);
        let now = points(&h, &id);
        assert!(now[1].price == Some(220.) && now[1].time == T0 + 270. * 60. && now[0] == before[0], "dragging a handle moves only that anchor");
        CommandStack::undo_within(&mut h, |c| &mut c.commands).unwrap();
        assert_eq!(points(&h, &id), before, "the drag is one undo step");
    }

    // ── Trading lines (trading.ts) ─────────────────────────────────────────

    #[test]
    fn trading_lines_hover_drag_nudge_cancel_and_close() {
        use crate::core::trading_store::TradingLineOptions;
        use crate::engine::paint::view::{TradingHit, TradingHitKind};

        let mut h = make_host(Host::default());
        let options = TradingLineOptions {
            price: Some(150.),
            editable: Some(true),
            tooltip: Some("Limit".into()),
            modify_tooltip: Some("Drag to modify".into()),
            cancel_tooltip: Some("Cancel order".into()),
            ..Default::default()
        };
        let id = h.trading.create(&mut h.context, options).unwrap();
        // What the trading painter publishes: the body, then the cancel button at its right end.
        let paint = |h: &mut Chart| -> f64 {
            let line = h.trading.get(&id).unwrap().clone();
            let y = y_for_price(&h.plot_scale(), line.price);
            h.renderer.trading_screen = vec![
                TradingHit { line: line.clone(), y, x1: 0., x2: 400., hit: TradingHitKind::Body },
                TradingHit { line, y, x1: 400., x2: 420., hit: TradingHitKind::Cancel },
            ];
            y
        };
        let y = paint(&mut h);
        mv(&mut h, 200., y + 5.);
        assert!(
            h.renderer.hover_trading_line_id.as_deref() == Some(id.as_str())
                && h.gestures.cursor() == Cursor::NsResize
                && h.gestures.tooltip().map(|t| t.text.as_str()) == Some("Limit. Drag to modify"),
            "an editable line shows the drag cursor and its tooltips"
        );
        mv(&mut h, 410., y);
        assert!(h.gestures.cursor() == Cursor::Pointer && h.gestures.tooltip().map(|t| t.text.as_str()) == Some("Cancel order"), "the cancel button shows a pointer and its tooltip");

        h.context.selected_shape_id = Some("shape_1".into());
        drag(&mut h, (200., y), (200., y - 30.), &[(200., y - 10.)]);
        let line = h.trading.get(&id).unwrap();
        assert!(near(line.price, 180., 1e-9) && h.context.selected_trading_line_id.as_deref() == Some(id.as_str()) && h.context.selected_shape_id.is_none(), "dragging an editable line moves it and selects it");
        assert!(key(&mut h, "ArrowUp") && near(h.trading.get(&id).unwrap().price, 180.01, 1e-9), "ArrowUp nudges the selected line one tick");
        let shift_up = KeyEvent { key: "ArrowUp".into(), shift: true, ..Default::default() };
        assert!(GestureController::key_down(&mut h, &shift_up) && near(h.trading.get(&id).unwrap().price, 180.11, 1e-9), "Shift+ArrowUp nudges ten ticks");

        let start = h.trading.get(&id).unwrap().price;
        let y = paint(&mut h);
        down(&mut h, 200., y);
        mv(&mut h, 200., y - 30.);
        assert!(h.trading.get(&id).unwrap().price != start && h.gestures.drag_kind() == Some("trading"));
        assert!(key(&mut h, "Escape") && h.trading.get(&id).unwrap().price == start, "Escape restores the price the drag started from");
        up(&mut h, 200., y - 30.);

        paint(&mut h);
        click(&mut h, 410., y);
        assert!(h.trading.get(&id).is_none(), "the cancel button cancels the line");
    }

    // ── drawing-events.mjs: a horizontal line from the canvas ─────────────

    #[test]
    fn a_horizontal_line_is_hovered_clicked_dragged_and_deselected() {
        let mut h = make_host(Host { range: range(100., 199.), bars: 200, ..Default::default() });
        let options = ShapeCreateInput { shape: Some("horizontal_line".into()), lock: Some(false), ..Default::default() };
        let point = ShapePoint { time: T0 + 150. * 60., price: Some(100.) };
        let id = h.shapes.create_points(&mut h.context, &mut h.commands, &[point], &options).unwrap();
        let paint = |h: &mut Chart| {
            let shape = h.shapes.get(&id).unwrap().clone();
            let y = y_for_price(&h.plot_scale(), shape.points[0].price.unwrap());
            h.renderer.shape_screen = vec![ShapeHit { shape, y, hit: ShapeHitKind::Body, z: None, hit_test: None }];
        };
        paint(&mut h);
        // Find the line's row: sweep the plot until a pointer hover reports the drag cursor.
        let x = 300.;
        let line_y = (10..300).map(f64::from).find(|&y| {
            mv(&mut h, x, y);
            h.gestures.cursor() == Cursor::NsResize
        });
        let line_y = line_y.expect("hovering the horizontal line shows its drag cursor") + 2.;
        h.context.take_events();
        click(&mut h, x, line_y);
        assert!(h.context.selected_shape_id.as_deref() == Some(id.as_str()) && drawing_events(&mut h) == [(id.clone(), "click".to_string())], "clicking a drawing selects it and fires drawing_event 'click'");
        down(&mut h, x, line_y);
        mv(&mut h, x, line_y + 20.);
        mv(&mut h, x, line_y + 30.);
        up(&mut h, x, line_y + 30.);
        let types: Vec<String> = drawing_events(&mut h).into_iter().map(|(_, t)| t).collect();
        assert_eq!(types.join(","), "move,points_changed", "dragging fires 'move' at most once per frame, then one 'points_changed'");
        assert!(near(h.shapes.get(&id).unwrap().points[0].price.unwrap(), 300. - (line_y + 30.), 1e-9), "the line follows the pointer's price");
        GestureController::focus(&mut h);
        key(&mut h, "Escape");
        assert!(h.context.selected_shape_id.is_none(), "Escape clears the selection");
        GestureController::animation_frame(&mut h);
        paint(&mut h);
        h.context.take_events();
        click(&mut h, x, line_y + 30.);
        assert_eq!(drawing_events(&mut h), [(id, "click".to_string())], "the dragged line is selected again where it was dropped");
    }

    // ── split-parity.mjs: the coordinator end to end ──────────────────────

    #[test]
    fn the_coordinator_routes_pans_pinches_wheels_keys_and_double_clicks() {
        let mut h = make_host(Host { bars: 0, range: range(0., 100.), ..Default::default() });
        h.renderer.price_min = 10.;
        h.renderer.price_max = 20.;
        down(&mut h, 100., 100.);
        mv(&mut h, 150., 100.);
        let crosshair = h.context.take_events().iter().any(|event| matches!(event, ChartEvent::CrosshairMoved { .. }));
        assert!(h.context.visible_range == range(-10., 90.) && crosshair, "pointer drags pan through the coordinator and publish the crosshair");
        GestureController::pointer_cancel(&mut h, &mouse(150., 100.));
        assert_eq!(h.context.visible_range.from, 0., "pointer cancel rolls the active drag back");

        GestureController::pointer_down(&mut h, &finger(2, 100., 100.));
        GestureController::pointer_down(&mut h, &finger(3, 200., 100.));
        GestureController::pointer_move(&mut h, &finger(3, 300., 100.));
        let pinched = span(&h);
        GestureController::pointer_cancel(&mut h, &finger(3, 300., 100.));
        assert!(pinched < 100. && span(&h) == 100., "a two-finger spread zooms in and cancel restores the range");

        let sideways = WheelEvent { x: 100., y: 100., delta_x: 30., ..Default::default() };
        assert!(!GestureController::wheel(&mut h, &sideways), "horizontal-only wheel gestures are left to the page");
        let zoom = WheelEvent { x: 250., y: 100., delta_y: 100., ..Default::default() };
        assert!(GestureController::wheel(&mut h, &zoom) && span(&h) > 100., "vertical wheel zooms out around the pointer");

        GestureController::focus(&mut h);
        assert!(key(&mut h, "f") && GestureController::focus_ring(&h).is_some_and(|ring| ring.color == "#fff" && ring.width == 2.), "keyboard input shows the focus ring and reaches handlers");
        h.context.set_scale_mode(
            ScaleModePatch { price_range: Some(Some(PriceRange { min: 1., max: 2. })), ..Default::default() },
            ScaleChangeReason::Api,
        );
        assert!(dbl_click(&mut h, 100., 100.) && h.context.auto_scale_price, "double-click resets scaling and fits content");
        GestureController::destroy(&mut h);
        assert!(GestureController::focus_ring(&h).is_none(), "destroy removes the focus ring");
    }

    #[test]
    fn handlers_against_the_chart() {
        let mut h = make_host(Host { bars: 0, range: range(0., 100.), ..Default::default() });
        h.renderer.price_min = 10.;
        h.renderer.price_max = 20.;
        h.context.selected_shape_id = Some("shape_1".into());
        down(&mut h, 100., 100.);
        assert!(h.gestures.drag_kind() == Some("pan") && h.context.selected_shape_id.is_none(), "an unclaimed press clears the selection and starts a pan");
        mv(&mut h, 150., 100.);
        assert_eq!(h.context.visible_range, range(-10., 90.), "pan moves the range by the dragged bar distance");
        h.context.take_events();
        GestureController::pointer_cancel(&mut h, &mouse(150., 100.));
        let republished = h.context.take_events().iter().any(|event| matches!(event, ChartEvent::ViewportChanged { .. }));
        assert!(h.context.visible_range == range(0., 100.) && republished, "a cancelled pan restores and republishes the start range");
        // A press right of the plot but below the main pane is no axis drag: consumed without one.
        assert!(down(&mut h, 600., 330.) && h.gestures.drag_kind().is_none(), "a press outside the plot is consumed without a drag");
        up(&mut h, 600., 330.);

        down(&mut h, 600., 100.);
        assert_eq!(h.gestures.drag_kind(), Some("priceScale"));
        mv(&mut h, 600., 250.);
        let window = h.context.price_range.unwrap();
        assert!(!h.context.auto_scale_price && window.max - window.min > 10., "dragging the price axis down expands the price range");
        GestureController::pointer_cancel(&mut h, &mouse(600., 250.));
        assert!(h.context.auto_scale_price && h.context.price_range.is_none(), "a cancelled price-axis drag restores auto-scale");

        assert!(key(&mut h, "+"), "+ is handled by the viewport handler");
        assert!(h.context.visible_range.to == 100. && h.context.visible_range.from > 0., "keyboard zoom keeps the right edge");
        assert!(!key(&mut h, "Tab"), "unhandled keys fall through every handler");
    }
}
