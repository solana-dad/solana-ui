//! The tokens' and the perps' logos, as the window draws them: read once
//! from the CDN, made pictures once, let go of when no page drew them for a
//! while. Till a logo has come, or when there is none, the initials.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dad_desktop_engine::api::Answer;
use dad_desktop_engine::meta::Logo;
use dad_desktop_engine::Query;
use gpui_kit::*;

use crate::shell::Desk;
use crate::theme::Palette;
use crate::ui;
use crate::zoom::px;

/// Pictures held for the window; past it the oldest are let go.
const HELD: usize = 300;
/// How long a picture just come takes to fade in.
const FADE_IN: Duration = Duration::from_millis(260);
const ANIMATION_FPS: f32 = 30.;

#[derive(Default)]
pub struct Logos {
    faces: RefCell<HashMap<Logo, Face>>,
    /// The ticks gone by: a picture's age, for letting the oldest go.
    ticks: u64,
}

struct Face {
    image: Arc<Image>,
    /// When it was made: it fades in from then.
    made: Instant,
    /// The tick it was last drawn on.
    seen: u64,
}

impl Logos {
    /// The picture for the window of `logo`'s WebP, made once, and whether
    /// it is still fading in.
    fn face(&self, logo: &Logo, webp: &Arc<Vec<u8>>) -> (Arc<Image>, bool) {
        let mut faces = self.faces.borrow_mut();
        let f = faces.entry(logo.clone()).or_insert_with(|| Face {
            image: Arc::new(Image::from_bytes(ImageFormat::Webp, webp.to_vec())),
            made: Instant::now(),
            seen: 0,
        });
        f.seen = self.ticks;
        (Arc::clone(&f.image), f.made.elapsed() < FADE_IN)
    }

    /// A tick went by: past [`HELD`], the pictures least lately drawn, to
    /// be let go of.
    pub fn evict(&mut self) -> Vec<Arc<Image>> {
        self.ticks += 1;
        let faces = self.faces.get_mut();
        if faces.len() <= HELD {
            return Vec::new();
        }
        let mut ages: Vec<u64> = faces.values().map(|f| f.seen).collect();
        ages.sort_unstable();
        let cut = ages[faces.len() - HELD / 2];
        let mut gone = Vec::new();
        faces.retain(|_, f| {
            let keep = f.seen >= cut;
            if !keep {
                gone.push(Arc::clone(&f.image));
            }
            keep
        });
        gone
    }
}

impl Desk {
    /// `logo`, `size` a side, faded in once it has come; till then the
    /// initials of `name`.
    pub fn logo(&self, logo: Logo, name: &str, size: f32, p: &Palette) -> AnyElement {
        let seed = match &logo {
            Logo::Token(id) | Logo::Perp(id) => id.clone(),
        };
        let webp = match self.engine.query(&Query::Logo(logo.clone()), Duration::MAX).value.as_deref() {
            Some(Answer::Logo(webp)) => webp.clone(),
            _ => None,
        };
        let Some(webp) = webp else {
            return ui::avatar(&seed, name, size, p).into_any_element();
        };
        let (face, fading) = self.logos.face(&logo, &webp);
        let picture = img(face).size(px(size)).flex_none().rounded(px(size * 0.26)).object_fit(ObjectFit::Cover);
        // Faded in once, as it comes; not again each time it scrolls into
        // view.
        if fading {
            picture
                .with_animation(
                    ElementId::Name(format!("logo-{seed}").into()),
                    Animation::new(FADE_IN).with_easing(ease_out_quint()).with_max_fps(ANIMATION_FPS),
                    |img, t| img.opacity(t),
                )
                .into_any_element()
        } else {
            picture.into_any_element()
        }
    }

    /// Solana's logo, `size` a side, with no background.
    pub fn sol_logo(&self, size: f32) -> AnyElement {
        img(crate::assets::solana()).size(px(size)).flex_none().object_fit(ObjectFit::Contain).into_any_element()
    }

    /// A token's logo.
    pub fn token_logo(&self, mint: &str, name: &str, size: f32, p: &Palette) -> AnyElement {
        self.logo(Logo::Token(mint.to_string()), name, size, p)
    }

    /// A perp's logo, by its market.
    pub fn perp_logo(&self, market: &str, name: &str, size: f32, p: &Palette) -> AnyElement {
        self.logo(Logo::Perp(market.to_string()), name, size, p)
    }
}
