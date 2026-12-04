//! Where the bridge listens, and what URL the phone is given.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

/// Default port. Above 1024 so no privileges are needed.
pub const DEFAULT_PORT: u16 = 8787;

/// How far the bridge is exposed.
///
/// Separate from "is it running", because the difference between the two is
/// the entire security question. Loopback is the default: a bridge reachable
/// from the network is reachable by everyone on that network, which on a
/// café or hotel Wi-Fi is everyone in the building.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Exposure {
    /// `127.0.0.1` — reachable only from this machine, so a phone needs a
    /// tunnel (`adb reverse`, Tailscale, SSH).
    #[default]
    Loopback,
    /// `0.0.0.0` — reachable from the local network. Requires the user to
    /// say so explicitly.
    Lan,
}

impl Exposure {
    pub fn bind_ip(self) -> IpAddr {
        match self {
            Exposure::Loopback => IpAddr::V4(Ipv4Addr::LOCALHOST),
            Exposure::Lan => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        }
    }

    pub fn bind_addr(self, port: u16) -> SocketAddr {
        SocketAddr::new(self.bind_ip(), port)
    }

    /// Whether this exposure needs the user to have agreed to it.
    pub fn needs_consent(self) -> bool {
        matches!(self, Exposure::Lan)
    }
}

/// The address a phone should be pointed at.
///
/// `None` for loopback: there is no address another device can reach, and
/// printing `127.0.0.1` into a QR code would produce one that silently fails
/// on the phone — it resolves, to the phone itself.
pub fn reachable_host(exposure: Exposure, interfaces: &[IpAddr]) -> Option<IpAddr> {
    if exposure == Exposure::Loopback {
        return None;
    }
    interfaces
        .iter()
        .copied()
        .find(|ip| is_usable_lan_address(*ip))
}

/// Whether an interface address is one a phone could connect to.
fn is_usable_lan_address(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            // Link-local (169.254/16) means DHCP failed; it is not routable
            // in practice and would produce a QR that never connects.
            !v4.is_loopback() && !v4.is_link_local() && !v4.is_unspecified() && !v4.is_multicast()
        }
        // IPv6 is skipped rather than guessed at: a global v6 address in a
        // QR code is an address reachable from outside the LAN, which is a
        // different exposure than the one the user agreed to.
        IpAddr::V6(_) => false,
    }
}

/// This machine's address on the local network.
///
/// Found by asking the OS which source address it would use to reach an
/// off-link address. No packet is sent — a UDP socket is connectionless, so
/// `connect` only fixes the route — which keeps this free of a dependency on
/// an interface-enumeration crate and automatically picks the interface that
/// actually carries traffic, rather than the first one in a list.
pub fn local_address() -> Option<IpAddr> {
    // 192.0.2.1 is TEST-NET-1 (RFC 5737): reserved for documentation and
    // guaranteed not to be a host anyone is talking to.
    let socket = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    let ip = socket.local_addr().ok()?.ip();
    is_usable_lan_address(ip).then_some(ip)
}

/// The URL to encode into the QR code.
///
/// The token goes in the **fragment**, not the query string. A fragment is
/// never sent to the server, so it stays out of access logs; it does not
/// travel in `Referer`; and it is not part of what a proxy sees. The page
/// reads it from `location.hash` and sends it as an `Authorization` header.
pub fn phone_url(host: IpAddr, port: u16, token: &str) -> String {
    format!("http://{host}:{port}/#t={token}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v4(a: u8, b: u8, c: u8, d: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(a, b, c, d))
    }

    #[test]
    fn loopback_is_the_default() {
        // Anything else would expose transcripts to the network without
        // anyone having asked for it.
        assert_eq!(Exposure::default(), Exposure::Loopback);
        assert!(Exposure::default().bind_ip().is_loopback());
        assert!(!Exposure::Loopback.needs_consent());
    }

    #[test]
    fn lan_exposure_binds_wide_and_needs_consent() {
        assert_eq!(Exposure::Lan.bind_ip(), v4(0, 0, 0, 0));
        assert!(Exposure::Lan.needs_consent());
    }

    #[test]
    fn loopback_offers_no_phone_address() {
        // A QR pointing at 127.0.0.1 resolves on the phone — to the phone.
        // Better to offer nothing than something that fails confusingly.
        assert_eq!(
            reachable_host(Exposure::Loopback, &[v4(192, 168, 1, 5)]),
            None
        );
    }

    #[test]
    fn a_routable_address_is_picked_for_the_qr() {
        let found = reachable_host(
            Exposure::Lan,
            &[v4(127, 0, 0, 1), v4(169, 254, 3, 4), v4(192, 168, 1, 5)],
        );
        assert_eq!(found, Some(v4(192, 168, 1, 5)));
    }

    #[test]
    fn link_local_and_loopback_are_not_offered() {
        // 169.254/16 means DHCP failed: the QR would never connect.
        assert_eq!(
            reachable_host(Exposure::Lan, &[v4(127, 0, 0, 1), v4(169, 254, 3, 4)]),
            None
        );
    }

    #[test]
    fn ipv6_is_skipped_rather_than_guessed_at() {
        // A global v6 address is reachable from beyond the LAN, which is a
        // wider exposure than the user agreed to.
        let v6: IpAddr = "2001:db8::1".parse().unwrap();
        assert_eq!(reachable_host(Exposure::Lan, &[v6]), None);
    }

    #[test]
    fn the_local_address_is_a_real_lan_address_or_nothing() {
        // Machine-dependent, so the assertion is on the shape: whatever it
        // returns must be something a phone could dial.
        // `None` is legitimate when offline, so only the Some case asserts.
        if let Some(ip) = local_address() {
            assert!(is_usable_lan_address(ip), "{ip} is not dialable");
            assert!(!ip.is_loopback(), "{ip}");
        }
    }

    #[test]
    fn the_token_goes_in_the_fragment_not_the_query() {
        // A fragment never reaches the server, so it stays out of access
        // logs and out of Referer.
        let url = phone_url(v4(192, 168, 1, 5), 8787, "SECRET");
        assert_eq!(url, "http://192.168.1.5:8787/#t=SECRET");
        let (before_hash, _) = url.split_once('#').unwrap();
        assert!(!before_hash.contains("SECRET"), "{url}");
    }
}
