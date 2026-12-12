//! The lock: while the vault is shut, or not made yet, the window is its
//! door and nothing else. No page, no sidebar, no tab draws behind it, and
//! the tabs' keys, Ctrl+K and the mouse's back and forward do nothing; the
//! title bar keeps its drag and Windows' caption buttons. A lock from the
//! sidebar or Settings, or the device's own after 15 minutes away, brings
//! the door back at once: the fields that held a password or a key are
//! emptied, and the password's takes the keys.
//!
//! The wallet file can be changed at the door too (`settings.rs`, which
//! restarts the app): a forgotten password is not a window with no way out.

use gpui_kit::component::input::{Input, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use gpui_kit::component::{h_flex, v_flex, Sizable as _};

use crate::shell::{self, Desk};
use crate::sidebar::take;
use crate::theme::{Pal, Palette};
use crate::ui::{self, Tone};
use crate::{assets, fmt};
use crate::zoom::px;

/// The device's minimum.
pub const MIN_PASSWORD: usize = 8;
/// The door's width.
const DOOR_W: f32 = 300.;

fn field(input: &Entity<InputState>, h: f32, p: &Palette, window: &Window, cx: &App) -> Div {
    let take_keys = input.clone();
    ui::field_frame(ui::has_focus(input, window, cx), p)
        .h(px(h))
        .cursor_text()
        // A click anywhere in the frame, not only on the words, gives it the keys.
        .on_mouse_down(MouseButton::Left, move |_, window, cx| take_keys.update(cx, |s, cx| s.focus(window, cx)))
        .child(div().flex_1().min_w_0().child(Input::new(input).appearance(false).small()))
}

impl Desk {
    /// Enter at the door: make the vault, or open it.
    pub fn vault_enter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dev.busy {
            return;
        }
        if !self.dev.exists {
            let p = self.password.read(cx).value();
            let c = self.confirm.read(cx).value();
            if p.chars().count() < MIN_PASSWORD || p != c {
                return;
            }
            let p = take(&self.password, window, cx);
            let _ = take(&self.confirm, window, cx);
            self.device.create(p);
        } else if !self.dev.unlocked {
            let p = take(&self.password, window, cx);
            self.device.unlock(p);
        }
    }

    /// The door's first draw since the vault shut: what was typed behind it
    /// is let go, and the password's field takes the keys.
    fn shut(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for f in [&self.password, &self.confirm, &self.secret, &self.old_password, &self.new_password] {
            let _ = take(f, window, cx);
        }
        self.password.update(cx, |s, cx| s.focus(window, cx));
    }

    /// The window while the vault is shut: its door, the wallet file under
    /// it, the title bar's frame over it.
    pub fn lock_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.just_shut) {
            self.shut(window, cx);
        }
        let p = cx.pal();
        let made = self.dev.exists;
        let busy = self.dev.busy;
        let (typed, matches) = {
            let pw = self.password.read(cx).value();
            let again = self.confirm.read(cx).value();
            (pw.chars().count(), pw == again || again.chars().count() < pw.chars().count())
        };
        let ready = !busy && {
            let pw = self.password.read(cx).value();
            made || (pw.chars().count() >= MIN_PASSWORD && pw == self.confirm.read(cx).value())
        };
        // Making the vault: what the password still lacks, as it is typed.
        let lacks = if made || ready {
            None
        } else if typed < MIN_PASSWORD {
            Some(format!("At least {MIN_PASSWORD} characters ({typed} of {MIN_PASSWORD})"))
        } else if !matches {
            Some("The two passwords differ".to_string())
        } else {
            Some("Type it again to confirm".to_string())
        };
        let (icon, title, sub) = if made {
            ("lock", "Locked", "Unlock the vault to open the app.")
        } else {
            ("wallet", "Create a vault", "Your keys stay on this computer, encrypted.")
        };
        let word = match (made, busy) {
            (true, false) => "Unlock",
            (true, true) => "Unlocking…",
            (false, false) => "Create vault",
            (false, true) => "Creating…",
        };
        let error = (!busy).then(|| self.dev.error.clone()).flatten();

        let door = v_flex()
            .w(px(DOOR_W))
            .gap(px(8.))
            .child(
                v_flex()
                    .items_center()
                    .gap(px(6.))
                    .pb(px(16.))
                    .child(img(crate::assets::brand()).size(px(56.)).flex_none())
                    .child(
                        h_flex()
                            .mb(px(14.))
                            .gap(px(5.))
                            .items_center()
                            .text_size(px(12.))
                            .text_color(p.muted)
                            .child(ui::icon(icon).size(px(12.)).text_color(p.muted))
                            .child("solana-ui"),
                    )
                    .child(
                        div()
                            .text_size(px(20.))
                            .line_height(px(26.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text)
                            .child(title),
                    )
                    .child(
                        div()
                            .text_center()
                            .text_size(px(13.))
                            .line_height(px(18.))
                            .text_color(p.muted)
                            .child(sub),
                    ),
            )
            .child(field(&self.password, 36., &p, window, cx))
            .when(!made, |d| d.child(field(&self.confirm, 36., &p, window, cx)))
            .child(
                ui::button("enter", word, Tone::Solid, &p, ready)
                    .w_full()
                    .h(px(36.))
                    .when(ready, |d| d.on_click(cx.listener(|this, _, window, cx| this.vault_enter(window, cx)))),
            )
            .child(
                h_flex()
                    .pt(px(4.))
                    .min_h(px(20.))
                    .justify_center()
                    .gap(px(6.))
                    .text_size(px(12.))
                    .map(|d| match error {
                        Some(e) => d
                            .text_color(p.danger)
                            .child(ui::icon("circle-alert").size(px(13.)).text_color(p.danger))
                            .child(div().min_w_0().truncate().child(fmt::first_line(&e).to_string())),
                        None => match lacks {
                            Some(words) => d.text_color(if matches { p.faint } else { p.warning }).child(words),
                            None => d
                                .text_color(p.faint)
                                .child("Press")
                                .child(ui::keycap("Enter", &p))
                                .child(if made { "to unlock" } else { "to create it" }),
                        },
                    }),
            );

        let file = v_flex()
            .absolute()
            .bottom(px(24.))
            .left_0()
            .right_0()
            .items_center()
            .child(
                v_flex()
                    .w(px(DOOR_W))
                    .gap(px(6.))
                    .child(ui::field_label("Wallet file", &p).px(px(2.)))
                    .child(field(&self.vault_file, 30., &p, window, cx))
                    .child(ui::field_hint("Enter another path to restart with that file.", None, &p).px(px(2.))),
            );

        div()
            .id("lock")
            .size_full()
            .relative()
            .bg(p.shell)
            .text_color(p.text)
            .font_family(assets::SANS)
            .text_size(px(14.))
            .child(
                v_flex()
                    .size_full()
                    .pt(px(shell::TITLEBAR))
                    .pb(px(96.))
                    .items_center()
                    .justify_center()
                    .child(door),
            )
            .child(file)
            .child(shell::titlebar_frame(window, &p))
    }
}
