//! "Connect to phone" — the bridge's controls in the details panel.
//!
//! The consent flow is the point of this module. Turning the bridge on at
//! all is one decision; making it reachable from the network is a second,
//! separate one, because that is what changes who can read the transcript.

use adw::prelude::*;
use gtk::glib;
use pi_client::bridge::addr::Exposure;

/// What the panel currently shows.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum BridgeUi {
    /// Not running.
    #[default]
    Off,
    /// Running, with the URL a phone should open.
    On {
        exposure: Exposure,
        /// `None` on loopback, where no other device can reach it.
        url: Option<String>,
        port: u16,
    },
    /// Failed to start, with the reason.
    Failed(String),
}

/// What to say about who is connected.
///
/// Phrased as a count first: the question being answered is "is anybody
/// reading this?", and a list of rows answers it only after being counted.
/// Zero is stated rather than left blank — an exposed bridge with nobody on
/// it and an exposed bridge with a phone in another room must not look the
/// same.
pub fn viewers_summary(clients: &[pi_client::bridge::clients::Client]) -> String {
    match clients.len() {
        0 => "No devices connected".to_string(),
        1 => "1 device connected".to_string(),
        n => format!("{n} devices connected"),
    }
}

/// One line per viewer: what it is, where from, and for how long.
pub fn viewer_line(client: &pi_client::bridge::clients::Client) -> String {
    format!(
        "{} \u{b7} {} \u{b7} {} \u{b7} {}",
        client.id,
        client.device,
        client.address,
        crate::stats_format::duration(client.connected_for.as_millis() as u64)
    )
}

/// Build the bridge section.
pub fn section(
    state: &BridgeUi,
    clients: &[pi_client::bridge::clients::Client],
    on_toggle: impl Fn(bool) + 'static,
    on_expose: impl Fn() + 'static,
) -> gtk::Widget {
    let body = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(8)
        .build();

    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();

    let row = adw::ActionRow::builder()
        .title("Mirror to phone")
        .subtitle(match state {
            BridgeUi::On { port, .. } => format!("Serving on port {port}"),
            _ => "Watch this chat from another device".to_string(),
        })
        .build();
    let toggle = gtk::Switch::builder()
        .active(matches!(state, BridgeUi::On { .. }))
        .valign(gtk::Align::Center)
        .build();
    toggle.connect_state_set(move |_, on| {
        on_toggle(on);
        glib::Propagation::Proceed
    });
    row.add_suffix(&toggle);
    list.append(&row);
    body.append(&list);

    match state {
        BridgeUi::Off => {
            body.append(&caption(
                "Read-only: the phone can watch the conversation, not send messages.",
                &["dim-label"],
            ));
        }

        BridgeUi::Failed(reason) => {
            body.append(&caption(reason, &["error"]));
        }

        BridgeUi::On { exposure, url, .. } => match (exposure, url) {
            (Exposure::Lan, Some(url)) => {
                body.append(&qr_image(url));
                body.append(&caption(
                    url_without_token(url),
                    &["dim-label", "monospace"],
                ));
                // The warning stays on screen the whole time the bridge is
                // exposed, not just at the moment of consent: the risk is
                // ongoing, and a dialog is gone as soon as it is dismissed.
                body.append(&caption(
                    "Anyone on this network who has the link can read this chat. \
                     Traffic is not encrypted.",
                    &["warning"],
                ));
                body.append(&viewers(clients));
            }
            (Exposure::Lan, None) => {
                body.append(&caption(
                    "No network address found. Connect to Wi-Fi or a LAN and try again.",
                    &["warning"],
                ));
            }
            (Exposure::Loopback, _) => {
                body.append(&caption(
                    "Reachable from this computer only. To use a phone, allow \
                     access over the local network.",
                    &["dim-label"],
                ));
                let expose = gtk::Button::builder()
                    .label("Allow network access\u{2026}")
                    .halign(gtk::Align::Start)
                    .build();
                expose.connect_clicked(move |_| on_expose());
                body.append(&expose);
                // Loopback too: a browser on this machine can be watching,
                // and "nothing is connected" is worth being able to confirm
                // whichever way the bridge is bound.
                body.append(&viewers(clients));
            }
        },
    }

    crate::ui::window::details_section("Connect to phone", body.upcast())
}

/// The connected-devices block under the QR code.
fn viewers(clients: &[pi_client::bridge::clients::Client]) -> gtk::Widget {
    let box_ = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(2)
        .build();
    box_.append(&caption(&viewers_summary(clients), &["dim-label"]));
    for client in clients {
        box_.append(&caption(&viewer_line(client), &["dim-label", "monospace"]));
    }
    box_.upcast()
}

fn caption(text: &str, classes: &[&str]) -> gtk::Widget {
    let mut css: Vec<&str> = classes.to_vec();
    css.push("caption");
    gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .wrap(true)
        .selectable(true)
        .css_classes(css)
        .build()
        .upcast()
}

/// The URL with the token cut off, for showing on screen.
///
/// The QR carries the token; the printed URL does not. A token on screen is
/// a token in every screenshot and over every shoulder, and it cannot be
/// typed in usefully anyway.
pub fn url_without_token(url: &str) -> &str {
    url.split_once('#').map(|(head, _)| head).unwrap_or(url)
}

/// A QR code as a drawn widget.
fn qr_image(url: &str) -> gtk::Widget {
    let Ok(matrix) = crate::qr::encode(url) else {
        return caption("Could not render a QR code for this address.", &["error"]);
    };

    const PIXELS: i32 = 220;
    let area = gtk::DrawingArea::builder()
        .content_width(PIXELS)
        .content_height(PIXELS)
        .halign(gtk::Align::Center)
        .build();

    area.set_draw_func(move |_, cr, width, height| {
        // A quiet zone is part of the spec, not decoration: without it many
        // scanners will not see the code at all.
        const QUIET: usize = 4;
        let modules = matrix.size + QUIET * 2;
        let scale = (width.min(height) as f64) / modules as f64;

        // Always on white, never the theme background: a dark-themed QR is
        // inverted, and most scanners refuse to read it.
        cr.set_source_rgb(1.0, 1.0, 1.0);
        let _ = cr.paint();

        cr.set_source_rgb(0.0, 0.0, 0.0);
        for y in 0..matrix.size {
            for x in 0..matrix.size {
                if matrix.dark(x, y) {
                    cr.rectangle(
                        (x + QUIET) as f64 * scale,
                        (y + QUIET) as f64 * scale,
                        scale,
                        scale,
                    );
                }
            }
        }
        let _ = cr.fill();
    });

    area.upcast()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_printed_url_carries_no_token() {
        // It would otherwise be in every screenshot of this panel.
        let url = "http://192.168.1.5:8787/#t=SECRET";
        assert_eq!(url_without_token(url), "http://192.168.1.5:8787/");
        assert!(!url_without_token(url).contains("SECRET"));
    }

    #[test]
    fn a_url_without_a_fragment_is_left_alone() {
        assert_eq!(
            url_without_token("http://192.168.1.5:8787/"),
            "http://192.168.1.5:8787/"
        );
    }

    #[test]
    fn zero_connected_is_stated_rather_than_left_blank() {
        // An exposed bridge with nobody on it and an exposed bridge with a
        // phone in the next room must not look the same — the warning above
        // it only means something if this line answers "is anyone?".
        assert_eq!(viewers_summary(&[]), "No devices connected");
        assert_eq!(viewers_summary(&[client(1)]), "1 device connected");
        assert_eq!(
            viewers_summary(&[client(1), client(2)]),
            "2 devices connected"
        );
    }

    #[test]
    fn a_viewer_line_names_the_device_and_where_it_came_from() {
        let line = viewer_line(&client(7));
        assert!(line.contains("iPhone"), "{line}");
        assert!(line.contains("192.168.0.7"), "{line}");
        // The id is what tells two phones apart in the list.
        assert!(line.starts_with("7-1"), "{line}");
    }

    fn client(last: u8) -> pi_client::bridge::clients::Client {
        pi_client::bridge::clients::Client {
            id: format!("{last}-1"),
            device: "iPhone · Safari".into(),
            address: std::net::IpAddr::V4(std::net::Ipv4Addr::new(192, 168, 0, last)),
            connected_for: std::time::Duration::from_secs(90),
        }
    }
}
