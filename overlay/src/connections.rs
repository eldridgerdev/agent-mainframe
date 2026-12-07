//! The computers the overlay stays connected to: which is on screen, which
//! need you, and which to let go when there are too many. The pages themselves
//! belong to the app, so this is tested on any host.

use crate::address::{self, LOCAL};

/// Each connection is a live page, so only a few are kept.
pub const MAX_OPEN: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connection {
    pub origin: String,
    /// Agents needing you there, from its page title.
    pub attention: u32,
    used: u64,
}

#[derive(Debug, Default)]
pub struct Connections {
    /// In the order connected, which is the order the menu and hotkey use.
    list: Vec<Connection>,
    active: Option<String>,
    clock: u64,
}

impl Connections {
    pub fn iter(&self) -> impl Iterator<Item = &Connection> {
        self.list.iter()
    }

    pub fn active(&self) -> Option<&str> {
        self.active.as_deref()
    }

    fn touch(&mut self, origin: &str) {
        self.clock += 1;
        if let Some(c) = self.list.iter_mut().find(|c| c.origin == origin) {
            c.used = self.clock;
        }
    }

    /// Connect without putting it on screen. `false` if there's no room.
    pub fn add(&mut self, origin: &str) -> bool {
        if self.list.iter().any(|c| c.origin == origin) {
            return true;
        }
        if self.list.len() >= MAX_OPEN {
            return false;
        }
        self.list.push(Connection {
            origin: origin.to_string(),
            attention: 0,
            used: 0,
        });
        true
    }

    /// Put `origin` on screen, connecting if needed. Returns the connection
    /// dropped to make room: the one looked at longest ago.
    pub fn show(&mut self, origin: &str) -> Option<String> {
        let mut dropped = None;
        if !self.add(origin) {
            let oldest = self.list.iter().min_by_key(|c| c.used)?.origin.clone();
            self.list.retain(|c| c.origin != oldest);
            dropped = Some(oldest);
            self.add(origin);
        }
        self.active = Some(origin.to_string());
        self.touch(origin);
        dropped
    }

    /// Disconnect `origin`. If it was on screen, the one looked at most
    /// recently takes its place.
    pub fn close(&mut self, origin: &str) {
        self.list.retain(|c| c.origin != origin);
        if self.active.as_deref() == Some(origin) {
            let next = self.list.iter().max_by_key(|c| c.used);
            self.active = next.map(|c| c.origin.clone());
            if let Some(next) = self.active.clone() {
                self.touch(&next);
            }
        }
    }

    /// The connection after the one on screen, wrapping round.
    pub fn next(&self) -> Option<String> {
        let at = self
            .list
            .iter()
            .position(|c| Some(c.origin.as_str()) == self.active())?;
        (self.list.len() > 1).then(|| self.list[(at + 1) % self.list.len()].origin.clone())
    }

    /// Records a page's title. `true` if its count changed.
    pub fn set_title(&mut self, origin: &str, title: &str) -> bool {
        let count = attention_in(title);
        match self.list.iter_mut().find(|c| c.origin == origin) {
            Some(c) if c.attention != count => {
                c.attention = count;
                true
            }
            _ => false,
        }
    }

    /// Agents needing you on computers that aren't on screen.
    pub fn others_attention(&self) -> u32 {
        self.list
            .iter()
            .filter(|c| Some(c.origin.as_str()) != self.active())
            .map(|c| c.attention)
            .sum()
    }

    /// One origin a line, the one on screen first.
    pub fn saved(&self) -> String {
        self.active
            .iter()
            .map(String::as_str)
            .chain(
                self.list
                    .iter()
                    .map(|c| c.origin.as_str())
                    .filter(|o| Some(*o) != self.active()),
            )
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// The saved connections, on-screen one first.
pub fn parse_saved(text: &str) -> Vec<String> {
    let mut list = address::parse_recent(text);
    list.truncate(MAX_OPEN);
    list
}

/// AMF Remote titles its page "(2) AMF Remote" when two agents need you.
pub fn attention_in(title: &str) -> u32 {
    title
        .strip_prefix('(')
        .and_then(|rest| rest.split_once(')'))
        .and_then(|(count, _)| count.parse().ok())
        .unwrap_or(0)
}

/// What to call a computer in the menu: its short name, or the whole address
/// for an IP.
pub fn name(origin: &str) -> String {
    if origin == LOCAL {
        return "This computer".into();
    }
    let host = origin.split_once("://").map_or(origin, |(_, host)| host);
    let bare = host.split(':').next().unwrap_or(host);
    if bare.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return host.to_string();
    }
    bare.split('.').next().unwrap_or(bare).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn origins(c: &Connections) -> Vec<&str> {
        c.iter().map(|c| c.origin.as_str()).collect()
    }

    #[test]
    fn switching_keeps_the_others_connected() {
        let mut c = Connections::default();
        c.show("https://a");
        c.show("https://b");
        c.show("https://a");
        assert_eq!(origins(&c), ["https://a", "https://b"]);
        assert_eq!(c.active(), Some("https://a"));
        assert_eq!(c.next().as_deref(), Some("https://b"));
        c.show("https://b");
        assert_eq!(c.next().as_deref(), Some("https://a"));
        assert_eq!(c.saved(), "https://b\nhttps://a");
    }

    #[test]
    fn a_fifth_computer_drops_the_one_seen_longest_ago() {
        let mut c = Connections::default();
        for host in ["a", "b", "c", "d"] {
            c.show(&format!("https://{host}"));
        }
        c.show("https://a");
        assert_eq!(c.show("https://e").as_deref(), Some("https://b"));
        assert_eq!(
            origins(&c),
            ["https://a", "https://c", "https://d", "https://e"]
        );
        assert!(!c.add("https://f"));
    }

    #[test]
    fn closing_returns_to_the_last_one_seen() {
        let mut c = Connections::default();
        c.show("https://a");
        c.show("https://b");
        c.show("https://c");
        c.show("https://a");
        c.close("https://a");
        assert_eq!(c.active(), Some("https://c"));
        c.close("https://b");
        assert_eq!(c.next(), None);
        c.close("https://c");
        assert_eq!((c.active(), c.saved().as_str()), (None, ""));
    }

    #[test]
    fn counts_agents_waiting_elsewhere() {
        let mut c = Connections::default();
        c.show("https://a");
        c.show("https://b");
        assert!(c.set_title("https://a", "(2) AMF Remote"));
        assert!(!c.set_title("https://a", "(2) AMF Remote"));
        c.set_title("https://b", "(1) AMF Remote");
        assert_eq!(c.others_attention(), 2);
        c.set_title("https://a", "AMF Remote");
        assert_eq!(c.others_attention(), 0);
        assert!(!c.set_title("https://gone", "(9) AMF Remote"));
    }

    #[test]
    fn names_and_saved_list() {
        assert_eq!(name(LOCAL), "This computer");
        assert_eq!(name("https://desk.tail0.ts.net"), "desk");
        assert_eq!(name("http://10.0.0.5:47800"), "10.0.0.5:47800");
        assert_eq!(
            parse_saved("https://a\njunk line\nhttps://b"),
            ["https://a", "https://b"]
        );
    }
}
