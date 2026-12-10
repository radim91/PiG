//! Who is currently watching through the bridge.
//!
//! Exposing the transcript to the network is a consent the user gives once
//! and then lives with. "Anyone on this network with the link can read this
//! chat" is only a meaningful warning if the user can also see whether
//! anybody *is* — otherwise an open bridge and a watched one look identical,
//! and a phone left connected in another room is invisible.
//!
//! A client is one live `/api/stream` connection. Registration is tied to the
//! lifetime of that stream by a guard, so a phone that goes to sleep, loses
//! Wi-Fi or is simply closed drops off the list when its connection does —
//! there is nothing to time out and nothing to leak.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// One connected viewer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Client {
    /// Short, stable-per-connection handle shown in the UI.
    pub id: String,
    /// What kind of device it claims to be, from the User-Agent.
    pub device: String,
    /// The address it connected from.
    pub address: IpAddr,
    /// How long it has been connected.
    pub connected_for: Duration,
}

#[derive(Debug)]
struct Entry {
    id: String,
    device: String,
    address: IpAddr,
    since: Instant,
}

/// The live connections of one bridge.
#[derive(Debug, Default)]
pub struct Clients {
    entries: Mutex<HashMap<u64, Entry>>,
    next: AtomicU64,
}

impl Clients {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a connection; it is forgotten when the guard is dropped.
    pub fn register(self: &Arc<Self>, address: IpAddr, user_agent: Option<&str>) -> Registration {
        let key = self.next.fetch_add(1, Ordering::Relaxed);
        let entry = Entry {
            id: handle(address, key),
            device: describe(user_agent),
            address,
            since: Instant::now(),
        };
        tracing::info!(id = %entry.id, device = %entry.device, %address, "bridge viewer connected");
        self.entries.lock().expect("clients").insert(key, entry);
        Registration {
            clients: Arc::clone(self),
            key,
        }
    }

    /// Everyone currently watching, oldest connection first.
    pub fn list(&self) -> Vec<Client> {
        let now = Instant::now();
        let entries = self.entries.lock().expect("clients");
        let mut clients: Vec<Client> = entries
            .values()
            .map(|e| Client {
                id: e.id.clone(),
                device: e.device.clone(),
                address: e.address,
                connected_for: now.saturating_duration_since(e.since),
            })
            .collect();
        clients.sort_by_key(|c| std::cmp::Reverse(c.connected_for));
        clients
    }

    pub fn len(&self) -> usize {
        self.entries.lock().expect("clients").len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Drops the registration when the stream ends.
pub struct Registration {
    clients: Arc<Clients>,
    key: u64,
}

impl Drop for Registration {
    fn drop(&mut self) {
        if let Some(entry) = self
            .clients
            .entries
            .lock()
            .expect("clients")
            .remove(&self.key)
        {
            tracing::info!(id = %entry.id, "bridge viewer disconnected");
        }
    }
}

/// A short handle for one connection.
///
/// Derived from the address and a per-bridge counter rather than being
/// random: two phones on one network differ by address, and the same phone
/// reconnecting is a *different* connection, which the user should be able to
/// tell apart from the one that never dropped. Not a fingerprint and not
/// stable across reconnects — it exists to name a row, not to identify a
/// person.
fn handle(address: IpAddr, key: u64) -> String {
    // Last octet / group of the address is what distinguishes devices on one
    // LAN, and it is what the user can check against their phone's settings.
    let tail = match address {
        IpAddr::V4(v4) => format!("{}", v4.octets()[3]),
        IpAddr::V6(v6) => format!("{:x}", v6.segments()[7]),
    };
    format!("{tail}-{}", key + 1)
}

/// What to call the device, from its User-Agent.
///
/// Deliberately coarse. A User-Agent is self-reported and full of noise; the
/// user needs to tell "my phone" from "the laptop in the other room", not to
/// know a browser build. Anything unrecognised is "Unknown device" rather
/// than a raw string, which would put an attacker-controlled sentence into
/// the UI.
pub fn describe(user_agent: Option<&str>) -> String {
    let Some(ua) = user_agent else {
        return "Unknown device".to_string();
    };
    let ua = ua.to_ascii_lowercase();

    // Order matters: an iPad's UA says "Macintosh" on recent iPadOS, and
    // every Android browser also says "Linux".
    let kind = if ua.contains("ipad") {
        "iPad"
    } else if ua.contains("iphone") || ua.contains("ipod") {
        "iPhone"
    } else if ua.contains("android") {
        "Android"
    } else if ua.contains("macintosh") || ua.contains("mac os") {
        "Mac"
    } else if ua.contains("windows") {
        "Windows"
    } else if ua.contains("linux") || ua.contains("x11") {
        "Linux"
    } else {
        return "Unknown device".to_string();
    };

    let browser = if ua.contains("firefox") {
        Some("Firefox")
    } else if ua.contains("edg/") {
        Some("Edge")
    } else if ua.contains("chrome") || ua.contains("crios") {
        Some("Chrome")
    } else if ua.contains("safari") {
        Some("Safari")
    } else {
        None
    };

    match browser {
        Some(browser) => format!("{kind} \u{b7} {browser}"),
        None => kind.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn addr(last: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(192, 168, 0, last))
    }

    #[test]
    fn a_connection_is_listed_until_its_guard_is_dropped() {
        // The guard is the whole mechanism: a phone that sleeps or loses
        // Wi-Fi must leave the list when its stream does, with nothing to
        // time out.
        let clients = Arc::new(Clients::new());
        assert!(clients.is_empty());

        let first = clients.register(addr(42), Some("Mozilla/5.0 (iPhone) Safari"));
        assert_eq!(clients.len(), 1);
        assert_eq!(clients.list()[0].device, "iPhone · Safari");
        assert_eq!(clients.list()[0].address, addr(42));

        let second = clients.register(addr(43), None);
        assert_eq!(clients.len(), 2);

        drop(first);
        assert_eq!(clients.len(), 1);
        assert_eq!(clients.list()[0].address, addr(43));

        drop(second);
        assert!(clients.is_empty());
    }

    #[test]
    fn two_connections_from_one_address_are_told_apart() {
        // The same phone reconnecting is a different connection, and a user
        // looking at two rows needs to know they are two.
        let clients = Arc::new(Clients::new());
        let _a = clients.register(addr(42), None);
        let _b = clients.register(addr(42), None);
        let ids: Vec<String> = clients.list().into_iter().map(|c| c.id).collect();
        assert_eq!(ids.len(), 2);
        assert_ne!(ids[0], ids[1]);
        // Both name the address they came from.
        assert!(ids.iter().all(|id| id.starts_with("42-")), "{ids:?}");
    }

    #[test]
    fn an_unrecognised_user_agent_does_not_reach_the_ui_verbatim() {
        // A User-Agent is attacker-controlled text. It names a device class
        // or it names nothing.
        assert_eq!(describe(None), "Unknown device");
        assert_eq!(
            describe(Some("<script>alert(1)</script>")),
            "Unknown device"
        );
        assert_eq!(describe(Some("curl/8.0")), "Unknown device");
    }

    #[test]
    fn device_classes_are_recognised_in_the_right_order() {
        // An iPad reports "Macintosh" on recent iPadOS, and every Android
        // browser also says "Linux": the first match must be the specific
        // one.
        assert!(
            describe(Some("Mozilla/5.0 (Macintosh; iPad; CPU OS 17) Safari")).starts_with("iPad")
        );
        assert!(describe(Some("Mozilla/5.0 (Linux; Android 14) Chrome/120")).starts_with("Android"));
        assert_eq!(
            describe(Some("Mozilla/5.0 (X11; Linux x86_64) Firefox/120")),
            "Linux · Firefox"
        );
        // Chrome's UA also contains "Safari"; the more specific wins.
        assert_eq!(
            describe(Some(
                "Mozilla/5.0 (Macintosh) AppleWebKit Chrome/120 Safari/537"
            )),
            "Mac · Chrome"
        );
    }

    #[test]
    fn the_longest_connected_viewer_is_listed_first() {
        let clients = Arc::new(Clients::new());
        let _first = clients.register(addr(1), None);
        std::thread::sleep(Duration::from_millis(5));
        let _second = clients.register(addr(2), None);

        let listed = clients.list();
        assert_eq!(listed[0].address, addr(1));
        assert!(listed[0].connected_for >= listed[1].connected_for);
    }
}
