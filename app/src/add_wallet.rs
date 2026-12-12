//! **Add a wallet**: a dialog over the page, opened by Portfolio's New wallet
//! and Import. One dialog, two ways in: a new keypair made on this computer,
//! or a key brought from another wallet. A name is optional in both (the
//! vault numbers the wallet when there is none). Enter adds, Escape, the
//! scrim or the cross closes. The dialog stays open until the device
//! answers: it closes on success, and shows the device's own words when it
//! refuses (a key that does not parse, a wallet already here).

use gpui_kit::*;
use gpui_kit::component::{h_flex, v_flex};
use zeroize::Zeroizing;

use crate::shell::{pick, Desk};
use crate::sidebar::{field, take};
use crate::theme::{Pal, Palette};
use crate::ui::{self, Tone};
use crate::{assets, fmt};
use crate::zoom::px;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddKind {
    New,
    Import,
}

/// The dialog while it is open.
#[derive(Debug)]
pub struct AddWallet {
    pub kind: AddKind,
    /// The device was asked, at this count of its changes, and has not
    /// answered yet.
    sent: Option<u64>,
    /// What the device refused, in words.
    failed: Option<String>,
}

impl Desk {
    /// The dialog, on one way or the other, with its first field ready.
    pub fn open_add(&mut self, kind: AddKind, window: &mut Window, cx: &mut Context<Self>) {
        self.portfolio.add = Some(AddWallet { kind, sent: None, failed: None });
        self.focus_add(kind, window, cx);
        cx.notify();
    }

    fn focus_add(&self, kind: AddKind, window: &mut Window, cx: &mut Context<Self>) {
        let first = if kind == AddKind::Import { &self.secret } else { &self.add_name };
        first.update(cx, |s, cx| s.focus(window, cx));
    }

    pub fn add_open(&self) -> bool {
        self.portfolio.add.is_some()
    }

    /// Closed: what was typed is let go the next time the desk draws.
    pub fn close_add(&mut self, cx: &mut Context<Self>) {
        if self.portfolio.add.take().is_some() {
            self.portfolio.add_stale = true;
            cx.notify();
        }
    }

    /// Ask the device for the wallet; the dialog waits for its answer.
    pub fn submit_add(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(add) = self.portfolio.add.as_mut() else {
            return;
        };
        if add.sent.is_some() {
            return;
        }
        let name = self.add_name.read(cx).value().trim().to_string();
        match add.kind {
            AddKind::New => self.device.generate(name),
            AddKind::Import => {
                let secret = Zeroizing::new(self.secret.read(cx).value().trim().to_string());
                if secret.is_empty() {
                    add.failed = Some("Paste the private key to import.".into());
                    cx.notify();
                    return;
                }
                self.device.import(name, secret);
            }
        }
        add.failed = None;
        add.sent = Some(self.dev.changes);
        cx.notify();
    }

    /// The device's answer, read as it is published: the dialog closes on
    /// success, or keeps what the trader typed and says why not.
    pub fn add_answered(&mut self, cx: &mut Context<Self>) {
        let Some(add) = self.portfolio.add.as_mut() else {
            return;
        };
        let Some(sent) = add.sent else {
            return;
        };
        if self.dev.changes == sent {
            return;
        }
        add.sent = None;
        let kind = add.kind;
        match self.dev.error.as_deref() {
            Some(e) if !self.dev.busy => {
                add.failed = Some(fmt::first_line(e).to_string());
            }
            _ => {
                self.close_add(cx);
                let p = cx.pal();
                self.toast(
                    if kind == AddKind::New { "Wallet created" } else { "Wallet imported" },
                    p.success,
                    None,
                );
            }
        }
        cx.notify();
    }

    /// A field's label, small over it.
    fn add_label(text: &'static str, p: &Palette) -> Div {
        ui::field_label(text, p)
    }

    pub fn add_wallet_dialog(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.pal();
        let Some(add) = self.portfolio.add.as_ref() else {
            return div().into_any_element();
        };
        let kind = add.kind;
        let sending = add.sent.is_some();
        let failed = add.failed.clone();

        let head = h_flex()
            .justify_between()
            .items_center()
            .child(
                h_flex()
                    .gap(px(10.))
                    .items_center()
                    .child(
                        div()
                            .size(px(28.))
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .rounded(px(6.))
                            .bg(p.wash(0.05))
                            .border_1()
                            .border_color(p.border)
                            .child(ui::icon(if kind == AddKind::Import { "key-round" } else { "wallet" }).size(px(15.)).text_color(p.muted)),
                    )
                    .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).text_color(p.text).child("Add a wallet")),
            )
            .child(
                ui::tool("add-close", "x", "Close (Esc)", &p, true)
                    .on_click(cx.listener(|this, _, _, cx| this.close_add(cx))),
            );

        let switch = ui::segmented(
            "add-kind",
            vec![(AddKind::New, "Create new".into()), (AddKind::Import, "Import".into())],
            &kind,
            &p,
            pick(cx, |this, k: &AddKind, window, cx| {
                if let Some(a) = this.portfolio.add.as_mut() {
                    if a.sent.is_none() && a.kind != *k {
                        a.kind = *k;
                        a.failed = None;
                        this.focus_add(*k, window, cx);
                        cx.notify();
                    }
                }
            }),
        );

        let note = |text: &'static str| div().text_size(px(12.5)).line_height(px(18.)).text_color(p.muted).child(text);
        let mut form = v_flex().gap(px(14.));
        form = match kind {
            AddKind::New => form.child(note(
                "Makes a new key pair on this computer, kept encrypted in your vault. \
                 Back it up from the wallet's menu in the sidebar: if the file is lost, so are its funds.",
            )),
            AddKind::Import => form
                .child(note("Bring in a wallet you already own."))
                .child(
                    v_flex()
                        .gap(px(6.))
                        .child(Self::add_label("Private key", &p))
                        .child(field(&self.secret, &p))
                        .child(ui::field_hint("A base58 key, or a solana-keygen file's [..] array.", None, &p)),
                ),
        };
        form = form.child(
            v_flex()
                .gap(px(6.))
                .child(Self::add_label("Name (optional)", &p))
                .child(field(&self.add_name, &p)),
        );
        if let Some(e) = failed {
            form = form.child(
                h_flex()
                    .px(px(10.))
                    .py(px(8.))
                    .gap(px(8.))
                    .items_start()
                    .rounded(px(6.))
                    .bg(p.danger.opacity(0.08))
                    .border_1()
                    .border_color(p.danger.opacity(0.25))
                    .text_size(px(12.))
                    .line_height(px(17.))
                    .text_color(p.danger)
                    .child(div().pt(px(1.)).child(ui::icon("circle-alert").size(px(14.)).text_color(p.danger)))
                    .child(div().flex_1().min_w_0().child(e)),
            );
        }

        let (go, going) = match kind {
            AddKind::New => ("Create wallet", "Creating…"),
            AddKind::Import => ("Import wallet", "Importing…"),
        };
        let footer = h_flex()
            .gap(px(8.))
            .items_center()
            .pt(px(16.))
            .border_t_1()
            .border_color(p.border)
            .child(
                h_flex()
                    .flex_1()
                    .gap(px(4.))
                    .items_center()
                    .text_size(px(11.5))
                    .text_color(p.faint)
                    .child(ui::keycap("Enter", &p))
                    .child(if kind == AddKind::New { "to create" } else { "to import" }),
            )
            .child(
                ui::button("add-cancel", "Cancel", Tone::Quiet, &p, true)
                    .on_click(cx.listener(|this, _, _, cx| this.close_add(cx))),
            )
            .child(
                ui::button("add-submit", if sending { going } else { go }, Tone::Solid, &p, !sending)
                    .on_click(cx.listener(|this, _, window, cx| this.submit_add(window, cx))),
            );

        let sheet = v_flex()
            .id("add-sheet")
            .w(px(440.))
            .max_w(relative(0.94))
            .max_h_full()
            .overflow_y_scroll()
            .p(px(20.))
            .gap(px(18.))
            .rounded(px(12.))
            .border_1()
            .border_color(p.border_strong)
            .bg(p.overlay)
            .shadow(vec![BoxShadow {
                color: hsla(0., 0., 0., if p.dark { 0.50 } else { 0.14 }),
                offset: point(px(0.), px(16.)),
                blur_radius: px(48.),
                spread_radius: px(0.),
                inset: false,
            }])
            .text_size(px(13.))
            .font_family(assets::SANS)
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(head)
            .child(div().flex().child(switch))
            .child(form)
            .child(footer);

        // Pinned to the window's corner, as the other dialogs are.
        div()
            .id("add-scrim")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .pt(px(72.))
            .pb(px(24.))
            .bg(hsla(0., 0., 0., if p.dark { 0.45 } else { 0.24 }))
            .occlude()
            .flex()
            .items_start()
            .justify_center()
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close_add(cx)))
            .child(sheet)
            .into_any_element()
    }

    /// What was typed in a dialog since closed, let go.
    pub fn add_forget(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.portfolio.add_stale) {
            for f in [&self.secret, &self.add_name] {
                let _: Zeroizing<String> = take(f, window, cx);
            }
        }
    }
}