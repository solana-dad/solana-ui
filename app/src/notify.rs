//! The system's notifications, for the Tracker while the window is in the
//! background. Showing one blocks (a COM call on Windows, D-Bus elsewhere),
//! so each goes on a thread of its own, never the window's; the Tracker
//! paces them (`tracker.rs`), so they are few.
//!
//! On Windows an unpackaged app has no AppUserModelID of its own: the toast
//! goes under the system's default one, which every unpackaged app shares.

pub fn show(title: String, body: String) {
    let spawned = std::thread::Builder::new().name("notify".into()).spawn(move || {
        let shown = notify_rust::Notification::new()
            .appname("solana-ui")
            .summary(&title)
            .body(&body)
            .show();
        if let Err(e) = shown {
            eprintln!("notification: {e}");
        }
    });
    if let Err(e) = spawned {
        eprintln!("notification: {e}");
    }
}
