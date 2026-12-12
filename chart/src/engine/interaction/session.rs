//! Port of raze-charts `src/engine/interaction/session.ts`.
//!
//! The active drag: routes moves to the DragSession a handler claimed,
//! commits it on the final pointer up, and cancels it on pointer cancel, when
//! a pinch takes over, or on Escape. Escape is caught at the window while a
//! drag is live, so it works wherever focus is. When the cancel rolled
//! something back, Escape is consumed so it does not also clear the selection
//! or the active tool; a press that has not moved anything yet is dropped
//! quietly and Escape keeps its normal meaning. After a cancel, moves are
//! ignored until every pointer is up, so nothing is re-applied on release.
//!
//! The tracker lives in the chart's gesture controller, so the calls that run
//! the session take the chart (the session is taken out, called with the
//! chart, and put back). The window key listener is
//! [`DragTracker::on_key`], which the coordinator runs before the focused
//! chart's handlers; the "Drag cancelled." announcement is dropped.

use crate::chart::Chart;

use super::types::{DragSession, KeyEvent};

#[derive(Default)]
pub struct DragTracker {
    session: Option<Box<dyn DragSession>>,
    cancelled: bool,
    /// Bumped by every start and drop, so a session taken out for a call is
    /// only put back when nothing replaced or dropped it meanwhile.
    generation: u64,
}

impl std::fmt::Debug for DragTracker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DragTracker")
            .field("session", &self.session.as_ref().map(|session| session.kind()))
            .field("cancelled", &self.cancelled)
            .finish()
    }
}

impl DragTracker {
    /// A session is live, or one was cancelled and its pointers are still down.
    pub fn busy(&self) -> bool {
        self.session.is_some() || self.cancelled
    }

    /// The live session's kind (`pan`, `shape`, `priceScale`, ...).
    pub fn kind(&self) -> Option<&'static str> {
        self.session.as_ref().map(|session| session.kind())
    }

    pub fn start(&mut self, session: Box<dyn DragSession>) {
        self.drop_session();
        self.session = Some(session);
        self.cancelled = false;
    }

    /// Route a move to the live session.
    pub fn move_to(chart: &mut Chart, x: f64, y: f64) {
        let tracker = &mut chart.gestures.drag;
        let Some(mut session) = tracker.session.take() else { return };
        let generation = tracker.generation;
        session.move_to(chart, x, y);
        let tracker = &mut chart.gestures.drag;
        if tracker.generation == generation && tracker.session.is_none() {
            tracker.session = Some(session);
        }
    }

    /// Every pointer is up: commit the live session.
    pub fn end(chart: &mut Chart) {
        let tracker = &mut chart.gestures.drag;
        let session = tracker.session.take();
        tracker.drop_session();
        tracker.cancelled = false;
        if let Some(mut session) = session {
            session.commit(chart);
        }
    }

    /// Roll the live session back. `hold` ignores later moves until every
    /// pointer is up. Returns whether a session was live and its cancel did not
    /// report that nothing had changed yet.
    pub fn cancel(chart: &mut Chart, hold: bool) -> bool {
        let tracker = &mut chart.gestures.drag;
        let session = tracker.session.take();
        tracker.drop_session();
        tracker.cancelled = hold && session.is_some();
        match session {
            Some(mut session) => session.cancel(chart),
            None => false,
        }
    }

    /// Forget the session without committing or rolling back (a pinch or long press took over).
    pub fn drop_session(&mut self) {
        self.session = None;
        self.generation = self.generation.wrapping_add(1);
    }

    /// The window-level Escape listener while a drag is live. Returns whether
    /// the key was consumed (`preventDefault` + `stopPropagation`).
    pub fn on_key(chart: &mut Chart, e: &KeyEvent) -> bool {
        if e.key != "Escape" || chart.gestures.drag.session.is_none() {
            return false;
        }
        if !DragTracker::cancel(chart, true) {
            return false;
        }
        chart.request_paint();
        true
    }
}
