//! Loopback redirect (RFC 8252). Google sends the browser to
//! `http://127.0.0.1:<port>/` (or `/callback` if that path was registered).

use std::collections::HashMap;
use url::Url;

/// What one browser request means for the sign-in that is waiting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CallbackOutcome {
    /// Not the loopback callback. Answer 404 and keep waiting.
    NotCallback,
    /// Callback whose `state` is not the one this sign-in minted. Keep waiting.
    WrongState,
    Code(String),
    /// Matching state, `error` set (the description may be empty).
    Denied { error: String, description: String },
    /// Matching state, but neither `code` nor `error`.
    MissingCode,
}

fn is_callback_path(path: &str) -> bool {
    matches!(path, "/" | "/callback")
}

/// `request_head` is the bytes read from the socket (request line + headers).
pub(crate) fn parse_callback(request_head: &str, expected_state: &str) -> CallbackOutcome {
    let target = request_head
        .lines()
        .next()
        .and_then(|line| line.split(' ').nth(1))
        .unwrap_or("/");
    let Ok(url) = Url::parse(&format!("http://127.0.0.1{target}")) else {
        return CallbackOutcome::NotCallback;
    };
    if !is_callback_path(url.path()) {
        return CallbackOutcome::NotCallback;
    }
    let q: HashMap<String, String> = url.query_pairs().into_owned().collect();
    if q.get("state").map(String::as_str) != Some(expected_state) {
        return CallbackOutcome::WrongState;
    }
    if let Some(error) = q.get("error").filter(|e| !e.is_empty()) {
        return CallbackOutcome::Denied {
            error: error.clone(),
            description: q.get("error_description").cloned().unwrap_or_default(),
        };
    }
    match q.get("code").map(String::as_str).filter(|s| !s.is_empty()) {
        Some(code) => CallbackOutcome::Code(code.to_string()),
        None => CallbackOutcome::MissingCode,
    }
}

pub(crate) fn escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&#39;"),
            _ => o.push(c),
        }
    }
    o
}

const MARK: &str = include_str!("miref-mark.svg");
const CHECK: &str = r#"<svg class="state" viewBox="0 0 24 24" aria-hidden="true"><circle cx="12" cy="12" r="10"/><path d="m7.5 12.5 3 3 6-6.5"/></svg>"#;
const ALERT: &str = r#"<svg class="state" viewBox="0 0 24 24" aria-hidden="true"><circle cx="12" cy="12" r="10"/><path d="M12 7.5v5.5M12 16.5h.01"/></svg>"#;

// The colours are the MiRef app's light and dark themes.
const STYLE: &str = r#":root{color-scheme:light dark;--canvas:#dedede;--dot:#0000001f;--surface:#fff;--panel:#f0f2f5;--ink:#0d1320;--muted:#5a6576;--line:#cfcfcf;--tone:#3b5bdb;--shadow:0 12px 36px #0000001f}
.failed{--tone:#875000}
@media(prefers-color-scheme:dark){:root{--canvas:#16171a;--dot:#ffffff1f;--surface:#181d25;--panel:#252d38;--ink:#eef1f5;--muted:#a6afbc;--line:#36404e;--tone:#7c9cff;--shadow:0 16px 44px #00000073}.failed{--tone:#ffd18d}}
*{box-sizing:border-box}
html,body{min-height:100%;margin:0}
body{display:grid;min-height:100dvh;place-items:center;padding:24px 16px;background:radial-gradient(circle,var(--dot) 1px,transparent 1.5px) 0 0/22px 22px var(--canvas);color:var(--ink);font:15px/1.5 -apple-system,BlinkMacSystemFont,"SF Pro Text","Segoe UI",system-ui,sans-serif}
main{width:min(100%,400px);padding:28px;border:1px solid var(--line);border-radius:14px;background:var(--surface);box-shadow:var(--shadow)}
header{display:flex;align-items:center;justify-content:space-between;margin-bottom:24px}
.mark{display:block;width:44px;height:44px}
.state{width:24px;height:24px;fill:none;stroke:var(--tone);stroke-width:1.8;stroke-linecap:round;stroke-linejoin:round}
h1{margin:0 0 6px;font-size:21px;line-height:1.25;font-weight:650;letter-spacing:0}
p{margin:0;color:var(--muted)}
details{margin-top:18px;color:var(--muted);font-size:13px}
summary{cursor:pointer;border-radius:4px}
summary:focus-visible{outline:2px solid var(--tone);outline-offset:3px}
pre{overflow:auto;max-height:160px;margin:10px 0 0;padding:10px 12px;border:1px solid var(--line);border-radius:8px;background:var(--panel);color:var(--ink);font:12px/1.45 ui-monospace,SFMono-Regular,Menlo,monospace;white-space:pre-wrap;overflow-wrap:anywhere}"#;

fn page(title: &str, icon: &str, class: &str, body: &str, close: bool) -> String {
    let script = if close {
        "<script>setTimeout(function(){try{window.close()}catch(e){}},1200)</script>"
    } else {
        ""
    };
    format!(
        "<!doctype html><html lang=en><head><meta charset=utf-8>\
<meta name=viewport content=\"width=device-width,initial-scale=1\"><title>{title} - MiRef</title><style>{STYLE}</style></head>\
<body class=\"{class}\"><main><header>{MARK}{icon}</header><h1>{title}</h1>{body}</main>{script}</body></html>"
    )
}

pub(crate) fn success_page() -> String {
    page(
        "You're signed in",
        CHECK,
        "signed-in",
        "<p>Go back to MiRef to continue. You can close this tab.</p>",
        true,
    )
}

pub(crate) fn failure_page(line: &str, detail: &str) -> String {
    let details = if detail.trim().is_empty() {
        String::new()
    } else {
        format!("<details><summary>Technical details</summary><pre>{}</pre></details>", escape(detail))
    };
    page(
        "Sign-in didn't finish",
        ALERT,
        "failed",
        &format!("<p>{}</p>{details}", escape(line)),
        false,
    )
}

pub(crate) fn http_response(status: u16, reason: &str, html: Option<&str>) -> Vec<u8> {
    match html {
        None => format!("HTTP/1.1 {status} {reason}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").into_bytes(),
        Some(html) => {
            let head = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                html.len()
            );
            let mut out = head.into_bytes();
            out.extend_from_slice(html.as_bytes());
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get(target: &str) -> String {
        format!("GET {target} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
    }

    #[test]
    fn parses_code_and_ignores_a_wrong_state() {
        assert_eq!(
            parse_callback(&get("/callback?code=abc&state=s"), "s"),
            CallbackOutcome::Code("abc".into())
        );
        assert_eq!(
            parse_callback(&get("/?code=abc&state=s&scope=openid"), "s"),
            CallbackOutcome::Code("abc".into())
        );
        assert_eq!(
            parse_callback(&get("/callback?code=a%2Fb&state=s%20"), "s "),
            CallbackOutcome::Code("a/b".into())
        );
        assert_eq!(
            parse_callback(&get("/callback?code=abc&state=other"), "s"),
            CallbackOutcome::WrongState
        );
        assert_eq!(parse_callback(&get("/favicon.ico"), "s"), CallbackOutcome::NotCallback);
        assert_eq!(
            parse_callback(&get("/callback?state=s"), "s"),
            CallbackOutcome::MissingCode
        );
        assert_eq!(parse_callback(&get("/?state=s"), "s"), CallbackOutcome::MissingCode);
    }

    #[test]
    fn parses_access_denied_and_escapes_the_description() {
        let outcome = parse_callback(
            &get("/callback?error=access_denied&error_description=no%20%3Cscript%3E&state=s"),
            "s",
        );
        assert_eq!(
            outcome,
            CallbackOutcome::Denied {
                error: "access_denied".into(),
                description: "no <script>".into(),
            }
        );
        // An error wins over a code when both are present. A mixed query must not be exchanged.
        assert!(matches!(
            parse_callback(&get("/?code=abc&error=access_denied&state=s"), "s"),
            CallbackOutcome::Denied { .. }
        ));
        let html = failure_page("No access.", "access_denied: <script>alert(1)</script>");
        assert!(!html.contains("<script>alert"));
        assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
    }
}
