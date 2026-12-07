//! Your tailnet's computers, for the "Computers" screen: reading what
//! `tailscale status --json` says. Running the command is the app's job, so
//! this is tested on any host.

use serde_json::{Value, json};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    pub name: String,
    /// Its MagicDNS name, which is also where `tailscale serve` answers.
    pub host: String,
    pub online: bool,
    /// Whether AMF answered there; `None` until checked.
    pub ready: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tailnet {
    /// No `tailscale` on this PC.
    Missing,
    /// Installed, but signed out, stopped or not answering.
    Stopped,
    Devices(Vec<Device>),
}

/// A name safe to put in an address: letters, digits, dots and hyphens.
fn is_host(host: &str) -> bool {
    !host.is_empty()
        && host.contains('.')
        && !host.starts_with(['.', '-'])
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
}

/// The other computers in `tailscale status --json`, online ones first.
/// Phones and tablets can't run AMF, so they are left out.
pub fn parse_status(text: &str) -> Tailnet {
    let Ok(status) = serde_json::from_str::<Value>(text) else {
        return Tailnet::Stopped;
    };
    if status["BackendState"] != "Running" {
        return Tailnet::Stopped;
    }
    let mut devices: Vec<Device> = status["Peer"]
        .as_object()
        .into_iter()
        .flat_map(|peers| peers.values())
        .filter(|peer| !matches!(peer["OS"].as_str(), Some("android" | "iOS" | "tvOS")))
        .filter_map(|peer| {
            let host = peer["DNSName"].as_str()?.trim_end_matches('.');
            is_host(host).then(|| Device {
                name: host.split('.').next().unwrap_or(host).to_string(),
                host: host.to_string(),
                online: peer["Online"].as_bool().unwrap_or(false),
                ready: None,
            })
        })
        .collect();
    devices.sort_by(|a, b| b.online.cmp(&a.online).then_with(|| a.name.cmp(&b.name)));
    Tailnet::Devices(devices)
}

/// The script that hands the list to the Computers screen. JSON, so a device
/// name is only ever data there.
pub fn show_script(tailnet: &Tailnet) -> String {
    let value = match tailnet {
        Tailnet::Missing => json!({ "state": "missing" }),
        Tailnet::Stopped => json!({ "state": "stopped" }),
        Tailnet::Devices(devices) => json!({
            "state": "ok",
            "devices": devices.iter().map(|d| json!({
                "name": d.name,
                "address": format!("https://{}", d.host),
                "online": d.online,
                "ready": d.ready,
            })).collect::<Vec<_>>(),
        }),
    };
    format!("window.showDevices&&window.showDevices({value})")
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATUS: &str = r#"{
        "BackendState": "Running",
        "Self": {"DNSName": "me.tail0.ts.net.", "OS": "windows", "Online": true},
        "Peer": {
            "a": {"DNSName": "zed.tail0.ts.net.", "OS": "linux", "Online": true},
            "b": {"DNSName": "attic.tail0.ts.net.", "OS": "windows", "Online": false},
            "c": {"DNSName": "phone.tail0.ts.net.", "OS": "android", "Online": true},
            "d": {"DNSName": "desk.tail0.ts.net.", "OS": "macOS", "Online": true},
            "e": {"DNSName": "bad name\".ts.net.", "OS": "linux", "Online": true},
            "f": {"OS": "linux", "Online": true}
        }
    }"#;

    #[test]
    fn lists_other_computers_online_first() {
        let Tailnet::Devices(devices) = parse_status(STATUS) else {
            panic!("expected devices");
        };
        let seen: Vec<_> = devices
            .iter()
            .map(|d| (d.name.as_str(), d.online))
            .collect();
        assert_eq!(seen, [("desk", true), ("zed", true), ("attic", false)]);
        assert_eq!(devices[0].host, "desk.tail0.ts.net");
    }

    #[test]
    fn signed_out_or_unreadable_is_stopped() {
        assert_eq!(
            parse_status(r#"{"BackendState":"NeedsLogin"}"#),
            Tailnet::Stopped
        );
        assert_eq!(parse_status("not json"), Tailnet::Stopped);
        assert_eq!(
            parse_status(r#"{"BackendState":"Running","Peer":null}"#),
            Tailnet::Devices(vec![])
        );
    }

    #[test]
    fn the_screen_gets_addresses_as_data() {
        let script = show_script(&parse_status(STATUS));
        assert!(script.contains(r#""address":"https://zed.tail0.ts.net""#));
        assert!(script.starts_with("window.showDevices&&"));
        assert!(show_script(&Tailnet::Missing).contains(r#""state":"missing""#));
    }
}
