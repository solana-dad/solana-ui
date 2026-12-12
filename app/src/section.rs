//! Parts of the window drawn on their own, each a view of its own.
//!
//! GPUI draws again a view that was notified and the views around it, and
//! a hover, a scroll or an animation notifies the view its element is in.
//! Drawn by the desk itself, every such change drew the whole window; in a
//! part, it draws that part:
//!
//! - A **kept** part ([`Desk::section`], GPUI's cached view) is reused as it
//!   was laid out and painted until the desk changes (any notify of the
//!   desk) or something inside it asks. A row hovered in one column, the
//!   chart's crosshair moving, a picture fading in: the rest stays as it
//!   was. It is laid out at the size its place gives it.
//! - A **drawn** part ([`Desk::part`]) is drawn again with the desk, every
//!   frame, at its content's size, but its own hovers stay its own: the
//!   kept parts are not drawn again for them. The title bar is one: Windows'
//!   caption buttons and the drag area are registered at every frame, and a
//!   kept frame does not carry them.
//!
//! A change only some parts show draws those alone ([`Desk::redraw_parts`]).
//!
//! A part is drawn by a plain function of the desk, so it reads all it
//! shows from the desk's state when it is drawn, never from a capture that
//! could have gone stale while the part was kept.

use gpui_kit::*;

use crate::shell::Desk;

/// What draws a part: the desk, as the desk's own methods take it.
pub type Draw = fn(&mut Desk, &mut Window, &mut Context<Desk>) -> AnyElement;

pub struct Section {
    desk: WeakEntity<Desk>,
    draw: Draw,
    /// Kept between frames, laid out by its place rather than its content.
    kept: bool,
    /// Frames it waits, the desk changed, before it is drawn again: parts
    /// side by side that change together share their cost among frames.
    defer: u8,
    /// The desk changed, and it is to be drawn again after `defer` frames;
    /// whether those are counted yet.
    stale: bool,
    counting: bool,
    _desk: Subscription,
}

impl Section {
    fn new(desk: &Entity<Desk>, draw: Draw, kept: bool, defer: u8, cx: &mut Context<Section>) -> Section {
        Section {
            desk: desk.downgrade(),
            draw,
            kept,
            defer,
            stale: false,
            counting: false,
            // The desk changed: what this part shows may have.
            _desk: cx.observe(desk, |this, _, cx| this.redraw(cx)),
        }
    }

    /// Drawn again, now or after its frames: the desk, drawn in the frame
    /// to come, counts them ([`Desk::count_deferred`]).
    fn redraw(&mut self, cx: &mut Context<Self>) {
        if self.defer == 0 {
            cx.notify();
        } else {
            self.stale = true;
        }
    }
}

/// What runs at a frame's start.
type AtFrame = Box<dyn FnOnce(&mut Window, &mut App)>;

/// `f` at the start of the `n`th frame from now.
fn after_frames(window: &Window, n: u8, f: AtFrame) {
    if n <= 1 {
        window.on_next_frame(f);
    } else {
        window.on_next_frame(move |window, _| after_frames(window, n - 1, f));
    }
}

impl Render for Section {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let draw = self.draw;
        let content = self.desk.update(cx, |desk, cx| draw(desk, window, cx)).ok();
        if self.kept {
            // Laid out at the size its place gives it: the content fills it.
            div().size_full().flex().flex_col().children(content).into_any_element()
        } else {
            content.unwrap_or_else(|| Empty.into_any_element())
        }
    }
}

impl Desk {
    /// The kept part `key`, drawn by `draw`, laid out in its place by
    /// `style` (a size its content does not set: it fills it).
    pub fn section(&mut self, key: &'static str, style: StyleRefinement, draw: Draw, cx: &mut Context<Self>) -> AnyElement {
        self.section_deferred(key, style, draw, 0, cx)
    }

    /// A kept part drawn again `defer` frames after the desk changes.
    pub fn section_deferred(
        &mut self,
        key: &'static str,
        style: StyleRefinement,
        draw: Draw,
        defer: u8,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let part = self.part_view(key, draw, true, defer, cx);
        part.cached(style).into_any_element()
    }

    /// The drawn part `key`, drawn by `draw` with the desk, at its content's
    /// size.
    pub fn part(&mut self, key: &'static str, draw: Draw, cx: &mut Context<Self>) -> AnyElement {
        self.part_view(key, draw, false, 0, cx).into_any_element()
    }

    /// The parts `keys` drawn again, and nothing else: what changed shows
    /// in them alone. The first is drawn at once, so the desk is too, and
    /// counts the others' frames.
    pub fn redraw_parts(&self, keys: &[&str], cx: &mut Context<Self>) {
        for key in keys {
            if let Some(part) = self.sections.get(key) {
                part.update(cx, |part, cx| part.redraw(cx));
            }
        }
    }

    /// In the desk's frame: the deferred parts the desk changed are drawn
    /// again after their frames.
    pub fn count_deferred(&self, window: &Window, cx: &mut App) {
        for part in self.sections.values() {
            let (stale, counting, defer) = {
                let s = part.read(cx);
                (s.stale, s.counting, s.defer)
            };
            if !stale || counting {
                continue;
            }
            part.update(cx, |s, _| s.counting = true);
            let part = part.downgrade();
            after_frames(
                window,
                defer,
                Box::new(move |_, cx| {
                    let _ = part.update(cx, |s, cx| {
                        s.stale = false;
                        s.counting = false;
                        cx.notify();
                    });
                }),
            );
        }
    }

    fn part_view(&mut self, key: &'static str, draw: Draw, kept: bool, defer: u8, cx: &mut Context<Self>) -> Entity<Section> {
        let desk = cx.entity();
        self.sections
            .entry(key)
            .or_insert_with(|| cx.new(|cx| Section::new(&desk, draw, kept, defer, cx)))
            .clone()
    }
}
