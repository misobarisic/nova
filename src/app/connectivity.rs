//! App-wide "you're offline" signal for the offline pill (`AppWindow.offline`).
//!
//! A connected UDP socket sends nothing: `connect` only asks the OS for a
//! route, and fails at once with no usable interface (airplane mode, Wi-Fi
//! off, cable out). One cheap probe every few seconds on every platform, with
//! no child processes and no traffic. It cannot see a captive portal or a
//! router without upstream; those still surface as failed requests.
use super::*;
use std::net::UdpSocket;

const PROBE_EVERY: Duration = Duration::from_secs(4);

/// Any routable family counts: IPv4 or IPv6 public addresses (documentation
/// resolvers; nothing is ever sent to them).
fn has_route() -> bool {
    let v4 = UdpSocket::bind("0.0.0.0:0").and_then(|s| s.connect("1.1.1.1:53"));
    if v4.is_ok() {
        return true;
    }
    UdpSocket::bind("[::]:0")
        .and_then(|s| s.connect("[2606:4700:4700::1111]:53"))
        .is_ok()
}

/// Start the probe thread. Going offline needs two failed probes in a row
/// (a route can blink during a Wi-Fi handover); coming back is immediate.
pub(super) fn start(app: slint::Weak<AppWindow>) {
    let spawned = std::thread::Builder::new()
        .name("nova-connectivity".into())
        .spawn(move || {
            let mut published: Option<bool> = None;
            let mut failures = 0u8;
            loop {
                let online = has_route();
                failures = if online {
                    0
                } else {
                    failures.saturating_add(1)
                };
                let offline = failures >= 2;
                if published != Some(offline) && (offline || online) {
                    published = Some(offline);
                    let app = app.clone();
                    if slint::invoke_from_event_loop(move || {
                        if let Some(app) = app.upgrade() {
                            app.set_offline(offline);
                        }
                    })
                    .is_err()
                    {
                        return; // the event loop is gone
                    }
                }
                std::thread::sleep(PROBE_EVERY);
            }
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "connectivity probe unavailable");
    }
}
