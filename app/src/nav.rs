//! The pages, as the old app's rooms (`shared/src/shell/nav.ts`) with the
//! New tab before them, and a tab's history for back and forward.

use dad_desktop_engine::Lane;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Page {
    /// A new tab's page, and the app's first (`pages/new_tab.rs`).
    NewTab,
    Monitor,
    Discover,
    Perps,
    Portfolio,
    /// The wallets followed, and what they do (`pages/tracker.rs`).
    Tracker,
    /// A token's desk, by mint.
    Token(String),
    /// A perp market's desk, by its pubkey.
    Perp(String),
    Settings,
}

impl Page {
    /// The pages the New tab opens, in order.
    pub const ROOMS: [Page; 6] = [Page::Monitor, Page::Discover, Page::Perps, Page::Portfolio, Page::Tracker, Page::Settings];

    /// The page's name and icon, as its tab and the New tab show them. A
    /// desk's tab shows its market instead (`tabs.rs`).
    pub fn label(&self) -> (&'static str, &'static str) {
        match self {
            Page::NewTab => ("New tab", "search"),
            Page::Monitor => ("Monitor", "radar"),
            Page::Discover => ("Discover", "flame"),
            Page::Perps => ("Perpetuals", "chart-candlestick"),
            Page::Portfolio => ("Portfolio", "briefcase"),
            Page::Tracker => ("Tracker", "crosshair"),
            Page::Settings => ("Settings", "settings"),
            Page::Token(_) => ("Token", "coins"),
            Page::Perp(_) => ("Perp", "chart-candlestick"),
        }
    }

    /// What of the key's plan the page cannot be without. The Portfolio
    /// needs none as a whole: each of its parts says what it lacks. The
    /// Tracker says itself when its tape or its catch-up is refused.
    pub fn needs(&self) -> &'static [Lane] {
        match self {
            Page::Monitor | Page::Discover | Page::Perps | Page::Token(_) | Page::Perp(_) => &[Lane::Dad],
            Page::NewTab | Page::Portfolio | Page::Tracker | Page::Settings => &[],
        }
    }

    /// The page as `desktop.json` keeps its tab: its name, or a desk's kind
    /// and address.
    pub fn key(&self) -> String {
        match self {
            Page::NewTab => "new-tab".into(),
            Page::Monitor => "monitor".into(),
            Page::Discover => "discover".into(),
            Page::Perps => "perps".into(),
            Page::Portfolio => "portfolio".into(),
            Page::Tracker => "tracker".into(),
            Page::Settings => "settings".into(),
            Page::Token(mint) => format!("token:{mint}"),
            Page::Perp(id) => format!("perp:{id}"),
        }
    }

    /// A tab as kept. A bare address is a token's: the tabs were kept so
    /// when only tokens had them. `home` is the New tab's old name.
    pub fn from_key(key: &str) -> Option<Page> {
        Some(match key {
            "new-tab" | "home" => Page::NewTab,
            "monitor" => Page::Monitor,
            "discover" => Page::Discover,
            "perps" => Page::Perps,
            "portfolio" => Page::Portfolio,
            "tracker" => Page::Tracker,
            "settings" => Page::Settings,
            _ => match key.split_once(':') {
                Some(("token", mint)) if !mint.is_empty() => Page::Token(mint.into()),
                Some(("perp", id)) if !id.is_empty() => Page::Perp(id.into()),
                None if crate::shell::is_pubkey(key) => Page::Token(key.into()),
                _ => return None,
            },
        })
    }
}

/// Back and forward, as a browser keeps them for a tab.
#[derive(Debug, Default)]
pub struct History {
    back: Vec<Page>,
    forward: Vec<Page>,
}

impl History {
    /// Leaving `from` for another page.
    pub fn push(&mut self, from: Page) {
        self.back.push(from);
        if self.back.len() > 64 {
            self.back.remove(0);
        }
        self.forward.clear();
    }

    pub fn back(&mut self, current: Page) -> Option<Page> {
        let p = self.back.pop()?;
        self.forward.push(current);
        Some(p)
    }

    pub fn forward(&mut self, current: Page) -> Option<Page> {
        let p = self.forward.pop()?;
        self.back.push(current);
        Some(p)
    }

    pub fn can_back(&self) -> bool {
        !self.back.is_empty()
    }

    pub fn can_forward(&self) -> bool {
        !self.forward.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::Page;

    #[test]
    fn a_page_reads_back_from_its_key() {
        let mint = "So11111111111111111111111111111111111111112";
        for page in [Page::NewTab, Page::Monitor, Page::Tracker, Page::Settings, Page::Token(mint.into()), Page::Perp("p".into())] {
            assert_eq!(Page::from_key(&page.key()), Some(page));
        }
        assert_eq!(Page::from_key(mint), Some(Page::Token(mint.into())), "a tab kept before the New tab");
        assert_eq!(Page::from_key("home"), Some(Page::NewTab), "a tab kept while it was Home");
        assert_eq!(Page::from_key("token:"), None);
        assert_eq!(Page::from_key("nowhere"), None);
    }
}
