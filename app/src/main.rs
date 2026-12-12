//! **solana-ui**, the desktop app: the old app's rooms
//! (Monitor, Discover, Perpetuals, Portfolio, a token's desk) in one
//! shell, with the vault's wallets in the sidebar. Quotes and swaps are
//! routed and built on this machine on the book the streams keep
//! (`dad-desktop-engine`); the signing device (`dad_vault::Device`, a thread
//! of its own that holds the keys) reads every transaction and signs only
//! what the trader approves. It reads solana.dad: free with no key (one call
//! a second, the markets asked again over HTTP), every stream with a
//! solana.dad key, and the standard calls on an RPC of the trader's own if
//! one is set (`connection.rs`).

// A release build is a window and nothing else: no console behind it on
// Windows. A debug build keeps one, for the panics and the prints.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod connection;
mod add_wallet;
mod assets;
mod carousel;
mod chart;
mod fmt;
mod fps;
mod lock;
mod logos;
mod nav;
mod notify;
mod order;
mod pages;
mod perp_trade;
mod prefs;
mod review;
mod section;
mod shell;
mod sidebar;
mod tabs;
mod theme;
mod tracker;
mod trade;
mod transfer;
mod ui;
mod zoom;

use dad_desktop_engine::dad_vault::{device, Device};
use dad_desktop_engine::Engine;
use gpui_kit::*;

fn main() {
    // Before anything reads the data directory: an older name's becomes
    // solana-ui's, moved whole, once.
    let moved = device::migrate_data_dir();
    match &moved {
        device::Migration::None => {}
        device::Migration::Moved { from, to } => eprintln!("data directory: moved {} to {}", from.display(), to.display()),
        device::Migration::Kept { dir, why } => {
            eprintln!("data directory: kept {} where it is, the move failed: {why}", dir.display())
        }
    }
    let mut prefs = prefs::Prefs::load();
    if let device::Migration::Moved { from, to } = &moved {
        if prefs.moved(from, to) {
            prefs.save();
        }
    }
    let device = Device::open(
        prefs.vault_path(),
        device::Settings { policy: prefs.policy(), ..device::Settings::default() },
    );
    let engine = Engine::start(prefs.connection.clone(), prefs.dad.clone(), device.clone());
    gpui_kit::application()
        .with_assets(assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            ui::Tips::register(cx);
            assets::register_fonts(cx);
            assets::register_chart_icons();
            zoom::bind_keys(cx);
            tabs::bind_keys(cx);
            theme::apply(true, cx);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(1320.), px(860.)),
                    cx,
                ))),
                window_min_size: Some(size(px(zoom::MIN_W), px(zoom::MIN_H))),
                titlebar: Some(TitlebarOptions {
                    title: Some("solana-ui".into()),
                    appears_transparent: true,
                    traffic_light_position: Some(point(px(14.), px(14.))),
                }),
                app_id: Some("solana-ui".into()),
                icon: assets::window_icon(),
                app_owns_titlebar_drag: true,
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| shell::Desk::new(engine.clone(), device.clone(), prefs.clone(), window, cx))
            })
            .expect("the window");
        });
}
