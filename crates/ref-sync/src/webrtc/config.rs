//! Startup switch for WebRTC direct paths. Read once per sync node; unset means off.

/// Default public STUN server (one UDP request per gather).
pub const DEFAULT_STUN: &str = "stun:stun.cloudflare.com:3478";
const MAX_STUN: usize = 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebRtcConfig {
    pub enabled: bool,
    pub stun_urls: Vec<String>,
}

impl WebRtcConfig {
    pub fn disabled() -> Self {
        Self { enabled: false, stun_urls: Vec::new() }
    }

    /// `enabled`: only `"1"` turns it on. `stun`: `None` = default, blank = host candidates only,
    /// otherwise up to four comma-separated `stun:host[:port]` URLs. Any invalid value fails closed.
    pub fn from_values(enabled: Option<&str>, stun: Option<&str>) -> Self {
        if enabled.map(str::trim) != Some("1") {
            return Self::disabled();
        }
        let stun_urls = match stun.map(str::trim) {
            None => vec![DEFAULT_STUN.to_string()],
            Some("") => Vec::new(),
            Some(list) => match parse_stun_list(list) {
                Some(urls) => urls,
                None => return Self::disabled(),
            },
        };
        Self { enabled: true, stun_urls }
    }

    /// Native: `MIREF_WEBRTC` and `MIREF_WEBRTC_STUN` from the process environment.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn from_env() -> Self {
        let get = |k: &str| std::env::var(k).ok();
        Self::from_values(get("MIREF_WEBRTC").as_deref(), get("MIREF_WEBRTC_STUN").as_deref())
    }

    /// Web: localStorage `miref.webrtc` and `miref.webrtc.stun`; unavailable storage means off.
    #[cfg(target_arch = "wasm32")]
    pub fn from_local_storage() -> Self {
        let storage = web_sys::window().and_then(|w| w.local_storage().ok().flatten());
        let get = |k: &str| storage.as_ref().and_then(|s| s.get_item(k).ok().flatten());
        Self::from_values(get("miref.webrtc").as_deref(), get("miref.webrtc.stun").as_deref())
    }
}

fn parse_stun_list(list: &str) -> Option<Vec<String>> {
    let parts: Vec<&str> = list.split(',').map(str::trim).collect();
    if parts.is_empty() || parts.len() > MAX_STUN {
        return None;
    }
    parts.into_iter().map(parse_stun_url).collect()
}

/// Accepts exactly `stun:host[:port]` (host = DNS name, IPv4 or `[IPv6]`). No credentials, query,
/// path, `stuns:`/`turn:` schemes or port 0.
fn parse_stun_url(url: &str) -> Option<String> {
    let rest = url.strip_prefix("stun:")?;
    if rest.is_empty() || rest.contains(['@', '?', '/', '#', ' ']) {
        return None;
    }
    let (host, port) = if let Some(v6) = rest.strip_prefix('[') {
        let (addr, tail) = v6.split_once(']')?;
        addr.parse::<std::net::Ipv6Addr>().ok()?;
        (format!("[{addr}]"), tail.strip_prefix(':'))
    } else {
        match rest.split_once(':') {
            Some((h, p)) => (h.to_string(), Some(p)),
            None => (rest.to_string(), None),
        }
    };
    let name_ok = host.starts_with('[')
        || (!host.is_empty()
            && host.len() <= 253
            && host.split('.').all(|l| {
                !l.is_empty() && l.len() <= 63 && !l.starts_with('-') && !l.ends_with('-') && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            }));
    if !name_ok {
        return None;
    }
    let port: u16 = match port {
        None => 3478,
        Some(p) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => p.parse().ok().filter(|p| *p != 0)?,
        Some(_) => return None,
    };
    Some(format!("stun:{host}:{port}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unset_or_invalid_enable_value_is_off() {
        for v in [None, Some(""), Some("0"), Some("true"), Some("2")] {
            assert_eq!(WebRtcConfig::from_values(v, None), WebRtcConfig::disabled(), "{v:?}");
        }
    }

    #[test]
    fn stun_values() {
        let on = |stun| WebRtcConfig::from_values(Some("1"), stun);
        assert_eq!(on(None).stun_urls, [DEFAULT_STUN]);
        assert!(on(Some("")).enabled && on(Some("  ")).stun_urls.is_empty());
        assert_eq!(on(Some("stun:a.example, stun:[::1]:19302")).stun_urls, ["stun:a.example:3478", "stun:[::1]:19302"]);
        for bad in [
            "turn:a.example", "stuns:a.example", "stun:u:p@a.example", "stun:a.example:0", "stun:a.example:70000", "stun:a.example:x",
            "stun:", "stun:a..example", "stun:-a.example", "stun:a.example?transport=udp", "http://a.example",
            "stun:a,stun:b,stun:c,stun:d,stun:e", "stun:a.example,", "stun:[::1",
        ] {
            assert_eq!(on(Some(bad)), WebRtcConfig::disabled(), "{bad}");
        }
        assert_eq!(on(Some("stun:a,stun:b,stun:c,stun:d")).stun_urls.len(), 4);
    }
}
