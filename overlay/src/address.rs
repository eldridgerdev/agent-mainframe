//! Which computer the overlay is showing: reading typed addresses, the list of
//! recent ones, and the built-in "Computers" screen. No Windows APIs here, so
//! it is tested on any host.

/// The built-in screen. WebView2 serves a custom protocol `name` as
/// `http://name.<host>/`.
pub const CONNECT_URL: &str = "http://amfoverlay.connect/";
pub const PROTOCOL: &str = "amfoverlay";
/// AMF Remote on this computer (WSL2 forwards `localhost`).
pub const LOCAL: &str = "http://localhost:47800";
const MAX_RECENT: usize = 5;

/// Accepts http(s) URLs only, and makes sure they ask for the overlay layout.
pub fn with_overlay_param(url: &str) -> Result<String, String> {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(format!(
            "The address must start with http:// or https://: {url}"
        ));
    }
    if url.contains("overlay=") {
        return Ok(url.to_string());
    }
    let (base, hash) = url.split_once('#').unwrap_or((url, ""));
    let sep = if base.contains('?') { '&' } else { '?' };
    let hash = if hash.is_empty() {
        String::new()
    } else {
        format!("#{hash}")
    };
    Ok(format!("{base}{sep}overlay=1{hash}"))
}

/// `scheme://host[:port]` of a URL, for keeping the webview on AMF.
pub fn origin(url: &str) -> &str {
    let after_scheme = url.find("://").map_or(0, |i| i + 3);
    let end = url[after_scheme..]
        .find(['/', '?', '#'])
        .map_or(url.len(), |i| after_scheme + i);
    &url[..end]
}

/// A typed address as a URL to load. The scheme may be left off: this computer
/// gets `http`, anything else `https`. A pasted pairing link keeps its code.
pub fn normalize(input: &str) -> Result<String, String> {
    let input = input.trim();
    if input.is_empty() {
        return Err("Type the other computer's address.".into());
    }
    if input
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || "\"'<>\\".contains(c))
    {
        return Err(format!("That doesn't look like an address: {input}"));
    }
    let url = if input.contains("://") {
        input.to_string()
    } else {
        let host = input.split(['/', ':', '?', '#']).next().unwrap_or("");
        let scheme = if host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" {
            "http"
        } else {
            "https"
        };
        format!("{scheme}://{input}")
    };
    let authority = origin(&url).split_once("://").map_or("", |(_, a)| a);
    // A port, if given, is a number (`[::1]`'s colons are inside brackets).
    let port = authority
        .rsplit_once(':')
        .filter(|(_, port)| !port.ends_with(']'))
        .map(|(_, port)| port);
    if authority.is_empty()
        || authority.starts_with(':')
        || authority.contains('@')
        || port.is_some_and(|p| p.parse::<u16>().is_err())
    {
        return Err(format!("That doesn't look like an address: {input}"));
    }
    with_overlay_param(&canonical(&url))
}

/// `url` with its scheme and host lowercased and a default port dropped, as
/// WebView2 reports navigations. The origin is the key the page is kept on, so
/// `Desk.ts.net` or `:443` would otherwise refuse the page's own first load.
fn canonical(url: &str) -> String {
    let head = origin(url);
    let rest = &url[head.len()..];
    let Some((scheme, authority)) = head.split_once("://") else {
        return url.to_string();
    };
    let scheme = scheme.to_ascii_lowercase();
    let mut authority = authority.to_ascii_lowercase();
    let default_port = match scheme.as_str() {
        "https" => Some(":443"),
        "http" => Some(":80"),
        _ => None,
    };
    if let Some(port) = default_port
        && authority.ends_with(port)
    {
        authority.truncate(authority.len() - port.len());
    }
    format!("{scheme}://{authority}{rest}")
}

/// `list` with `origin` moved to the front, without repeats, capped.
pub fn remember(list: &[String], origin: &str) -> Vec<String> {
    std::iter::once(origin.to_string())
        .chain(list.iter().filter(|o| *o != origin).cloned())
        .take(MAX_RECENT)
        .collect()
}

/// The saved list, one origin per line. Lines that aren't addresses are skipped.
pub fn parse_recent(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| normalize(line).ok())
        .map(|url| origin(&url).to_string())
        .take(MAX_RECENT)
        .collect()
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn computer_button(address: &str, label: &str) -> String {
    format!(
        "<button type=\"button\" data-to=\"{}\">{}</button>",
        escape(address),
        escape(label)
    )
}

/// The "Computers" screen: this computer, the tailnet's computers, recent
/// ones, or type an address.
pub fn connect_page(recent: &[String]) -> String {
    let local = computer_button(LOCAL, "This computer");
    let mut recent: String = recent
        .iter()
        .filter(|o| *o != LOCAL)
        .map(|o| computer_button(o, o))
        .collect();
    if !recent.is_empty() {
        recent.insert_str(0, "<h2>Recent</h2>");
    }
    format!(
        r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><title>Computers</title>
<style>
html, body {{ margin: 0; background: #12161b !important; color: #e6ebf1; font: 14px system-ui, sans-serif; }}
body {{ padding: 14px; }}
h1 {{ font-size: 16px; margin: 0 0 10px; }}
h2 {{ font-size: 12px; margin: 14px 0 6px; color: #98a4b3; text-transform: uppercase; }}
small {{ display: block; color: #98a4b3; }}
.ready small {{ color: #4ade80; }}
p {{ color: #98a4b3; margin: 10px 0; line-height: 1.4; }}
button, input {{ display: block; box-sizing: border-box; width: 100%; margin: 0 0 6px; padding: 9px 11px;
  font: inherit; color: inherit; background: #1d232b; border: 1px solid #333c47; border-radius: 8px; }}
button {{ cursor: pointer; text-align: left; overflow-wrap: anywhere; }}
button:hover {{ border-color: #5b8def; }}
</style></head><body>
<h1>Computers</h1>
{local}
<h2>On your tailnet</h2>
<div id="devices"></div>
<p id="note">Asking Tailscale&hellip;</p>
<button type="button" id="refresh">Refresh</button>
{recent}
<p>Any other computer: its AMF Remote address. The first time, pair it with
the code from Ctrl+Space&nbsp;Q on that computer.</p>
<form><input id="address" placeholder="Address" autocomplete="off" spellcheck="false" required>
<button type="submit">Connect</button></form>
<script>
const go = (to) => window.ipc.postMessage("connect:" + to);
document.addEventListener("click", (e) => {{
  const to = e.target.closest("[data-to]")?.dataset.to;
  if (to) go(to);
}});
const note = document.getElementById("note");
const NOTES = {{
  missing: "Tailscale isn't installed in Windows. Get it from tailscale.com/download, sign in, then Refresh.",
  stopped: "Tailscale isn't signed in or running. Open it from the system tray, then Refresh.",
}};
// Called by the app with what `tailscale status` said.
window.showDevices = (result) => {{
  const devices = result.devices ?? [];
  document.getElementById("devices").replaceChildren(...devices.map((d) => {{
    const button = document.createElement("button");
    const detail = document.createElement("small");
    button.type = "button";
    button.dataset.to = d.address;
    button.textContent = d.name;
    detail.textContent = !d.online ? "offline"
      : d.ready === null ? "online, checking\u2026"
      : d.ready ? "AMF ready" : "online, AMF not answering";
    if (d.ready) button.className = "ready";
    button.append(detail);
    return button;
  }}));
  note.textContent = NOTES[result.state] ?? (devices.length ? "" : "No other computers on your tailnet.");
  note.hidden = !note.textContent;
}};
const ask = () => window.ipc.postMessage("devices");
document.getElementById("refresh").addEventListener("click", () => {{
  note.hidden = false;
  note.textContent = "Asking Tailscale\u2026";
  ask();
}});
ask();
document.querySelector("form").addEventListener("submit", (e) => {{
  e.preventDefault();
  go(document.getElementById("address").value);
}});
</script>
</body></html>"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_overlay_param() {
        assert_eq!(
            with_overlay_param("http://localhost:47800").unwrap(),
            "http://localhost:47800?overlay=1"
        );
        assert_eq!(
            with_overlay_param("https://a.ts.net/?code=1#/s/2").unwrap(),
            "https://a.ts.net/?code=1&overlay=1#/s/2"
        );
        assert!(with_overlay_param("file:///c:/x").is_err());
    }

    #[test]
    fn origin_of_url() {
        assert_eq!(
            origin("http://localhost:47800/?overlay=1"),
            "http://localhost:47800"
        );
        assert_eq!(origin("https://a.ts.net#/s/1"), "https://a.ts.net");
    }

    #[test]
    fn typed_addresses_get_a_scheme() {
        assert_eq!(
            normalize(" my-pc.tail.ts.net ").unwrap(),
            "https://my-pc.tail.ts.net?overlay=1"
        );
        assert_eq!(
            normalize("localhost:47800").unwrap(),
            "http://localhost:47800?overlay=1"
        );
        assert_eq!(
            normalize("127.0.0.1:47800/").unwrap(),
            "http://127.0.0.1:47800/?overlay=1"
        );
        assert_eq!(
            normalize("http://10.0.0.5:47800").unwrap(),
            "http://10.0.0.5:47800?overlay=1"
        );
    }

    #[test]
    fn origins_are_canonical_like_webview_reports_them() {
        assert_eq!(
            normalize("Desk.Tail.ts.net").unwrap(),
            "https://desk.tail.ts.net?overlay=1"
        );
        assert_eq!(
            normalize("HTTPS://desk.tail.ts.net:443/Path").unwrap(),
            "https://desk.tail.ts.net/Path?overlay=1"
        );
        assert_eq!(
            normalize("http://LocalHost:80").unwrap(),
            "http://localhost?overlay=1"
        );
        assert_eq!(
            normalize("http://desk:443").unwrap(),
            "http://desk:443?overlay=1"
        );
        assert_eq!(
            parse_recent("https://Desk.ts.net:443\n"),
            ["https://desk.ts.net"]
        );
    }

    #[test]
    fn rejects_what_is_not_an_address() {
        for bad in [
            "",
            "  ",
            "my pc",
            "file:///c:/x",
            "javascript:alert(1)//",
            "https://",
            "https://:80",
            "https://user@evil.example",
            "a\"b",
        ] {
            assert!(normalize(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn recent_computers_are_newest_first_without_repeats() {
        let list = parse_recent("https://a\nnot an address\nhttps://b/?code=123456\n");
        assert_eq!(list, ["https://a", "https://b"]);
        assert_eq!(remember(&list, "https://b"), ["https://b", "https://a"]);
        let many: Vec<String> = (0..9).map(|i| format!("https://h{i}")).collect();
        assert_eq!(remember(&many, "https://new").len(), MAX_RECENT);
    }

    #[test]
    fn the_screen_lists_this_computer_once_and_escapes_the_rest() {
        let page = connect_page(&[LOCAL.into(), "https://a&b".into()]);
        assert_eq!(
            page.matches("data-to=\"http://localhost:47800\"").count(),
            1
        );
        assert!(page.contains("data-to=\"https://a&amp;b\""));
    }
}
