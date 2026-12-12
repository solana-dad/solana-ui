//! The title bar's badge, a small plate at its left: the server's ping, or the
//! frames the window draws a second (Settings › Appearance picks).
//!
//! The frames are counted by a view of their own that asks for the next
//! frame as it draws: while it is on screen the window draws at the
//! screen's pace, so the number is what the screen and the app hold
//! together, the refresh rate at best. The view is not drawn while the
//! badge shows the ping, and nothing asks for frames then.

use std::time::{Duration, Instant};

use gpui_kit::component::h_flex;
use gpui_kit::*;
use serde::{Deserialize, Serialize};

use crate::assets;
use crate::theme::{Pal, Palette};
use crate::ui::{self, TipExt as _};
use crate::zoom::px;

/// The width of the badge, fixed so the title bar does not shift as the
/// number changes.
pub const WIDTH: f32 = 72.;
/// How long the frames are counted for a reading.
const WINDOW: Duration = Duration::from_millis(500);
/// A pause this long between frames starts the count again.
const STALE: Duration = Duration::from_millis(1500);

/// What the badge shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Badge {
    #[default]
    Ping,
    Fps,
}

/// The pill: a dot tinted by how well it goes, and a word.
pub fn pill(color: Hsla, word: String, about: String, p: &Palette) -> Stateful<gpui_kit::Div> {
    h_flex()
        .id("badge")
        .w(px(WIDTH))
        .h(px(22.))
        .gap(px(6.))
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .bg(p.wash(0.035))
        .border_1()
        .border_color(p.border)
        .font_family(assets::SANS)
        .text_size(px(11.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(p.muted)
        .occlude()
        .tip(about)
        .child(ui::dot(color))
        .child(div().font_features(ui::tabular()).child(word))
}

/// Counts the frames drawn, and is drawn as the badge.
pub struct FpsMeter {
    /// When the count began, and the frames since.
    since: Instant,
    frames: u32,
    last: Instant,
    /// The last reading, frames a second.
    fps: Option<u32>,
}

impl FpsMeter {
    pub fn new() -> FpsMeter {
        let now = Instant::now();
        FpsMeter { since: now, frames: 0, last: now, fps: None }
    }
}

impl Render for FpsMeter {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.pal();
        let now = Instant::now();
        if now.duration_since(self.last) > STALE {
            // Not drawn for a while: the old count says nothing.
            self.since = now;
            self.frames = 0;
            self.fps = None;
        }
        self.last = now;
        self.frames += 1;
        let elapsed = now.duration_since(self.since);
        if elapsed >= WINDOW {
            self.fps = Some((self.frames as f32 / elapsed.as_secs_f32()).round() as u32);
            self.since = now;
            self.frames = 0;
        }
        // The next frame draws this view again.
        window.request_animation_frame();
        let (color, word) = match self.fps {
            Some(f) => (
                if f >= 55 {
                    p.success
                } else if f >= 30 {
                    p.warning
                } else {
                    p.danger
                },
                format!("{f} fps"),
            ),
            None => (p.warning, "···".to_string()),
        };
        pill(color, word, "Frames drawn a second\nThe screen's refresh rate is the most".to_string(), &p)
    }
}
