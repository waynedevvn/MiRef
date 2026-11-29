//! Google `id_token` payload (and the same claims on the userinfo document).
//!
//! The token arrives on the TLS response from `oauth2.googleapis.com`, so this
//! decodes claims only. It does not fetch JWKS or check the signature.

use crate::GoogleUser;
use anyhow::{anyhow, bail, Context};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::Deserialize;

#[derive(Deserialize)]
struct Claims {
    #[serde(default)]
    sub: String,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    picture: Option<String>,
}

pub(crate) fn user_from_id_token(token: &str) -> anyhow::Result<GoogleUser> {
    let mut parts = token.split('.');
    let header = parts.next().unwrap_or("");
    let payload = parts.next().unwrap_or("");
    let sig = parts.next().unwrap_or("");
    if header.is_empty() || payload.is_empty() || sig.is_empty() || parts.next().is_some() {
        bail!("id_token is not a jwt");
    }
    let bytes = decode_b64url(payload).context("id_token payload")?;
    user_from_json(&bytes)
}

pub(crate) fn user_from_json(bytes: &[u8]) -> anyhow::Result<GoogleUser> {
    let claims: Claims = serde_json::from_slice(bytes).context("google user claims")?;
    let sub = claims.sub.trim().to_string();
    if sub.is_empty() {
        bail!("google user has no sub");
    }
    let email = claims.email.unwrap_or_default().trim().to_string();
    let name = claims.name.unwrap_or_default();
    let name = {
        let trimmed = name.trim();
        if trimmed.is_empty() { email.clone() } else { trimmed.to_string() }
    };
    let picture = claims.picture.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    Ok(GoogleUser { sub, email, name, picture })
}

/// Seconds-since-epoch expiry (`exp`) of a JWT id_token, or `None` when it cannot be read.
pub(crate) fn expiry(token: &str) -> Option<i64> {
    #[derive(Deserialize)]
    struct Exp {
        exp: i64,
    }
    let payload = token.split('.').nth(1)?;
    let bytes = decode_b64url(payload).ok()?;
    serde_json::from_slice::<Exp>(&bytes).ok().map(|c| c.exp)
}

/// Whether a cached id_token can still be handed to a peer: unreadable or within `margin` seconds of
/// `exp` counts as expired, so the caller runs a fresh bound sign-in instead of resending it.
pub(crate) fn usable(token: &str, now: i64, margin: i64) -> bool {
    expiry(token).is_some_and(|exp| now.saturating_add(margin) < exp)
}

fn decode_b64url(s: &str) -> anyhow::Result<Vec<u8>> {
    URL_SAFE_NO_PAD
        .decode(s.trim().trim_end_matches('='))
        .map_err(|e| anyhow!("base64url: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jwt_with(payload: &str) -> String {
        format!("e30.{}.c2ln", URL_SAFE_NO_PAD.encode(payload))
    }

    #[test]
    fn cached_identity_token_is_usable_only_before_its_expiry() {
        let token = jwt_with(r#"{"sub":"1","exp":10000}"#);
        assert_eq!(expiry(&token), Some(10000));
        assert!(usable(&token, 9000, 60));
        assert!(!usable(&token, 9950, 60), "inside the margin counts as expired");
        assert!(!usable(&token, 10001, 60));
        assert!(!usable("not-a-jwt", 0, 60), "unreadable tokens are never resent");
        assert!(!usable(&jwt_with(r#"{"sub":"1"}"#), 0, 60), "a token without exp is never resent");
    }

    // header {"alg":"none"} / payload with sub, email, name, picture / fake sig.
    const ID_TOKEN: &str = "eyJhbGciOiJub25lIn0.\
eyJzdWIiOiIxMTAxNjk0ODQ0NzQzODYyNzYzMzQiLCJlbWFpbCI6ImFkYUBlMTgudXMiLCJuYW1lIjoiQWRhIExvdmVsYWNlIiwicGljdHVyZSI6Imh0dHBzOi8vbGgzLmdvb2dsZXVzZXJjb250ZW50LmNvbS9hL2FkYSIsImF1ZCI6ImNsaWVudCIsImlzcyI6Imh0dHBzOi8vYWNjb3VudHMuZ29vZ2xlLmNvbSJ9.\
sig";

    #[test]
    fn decodes_id_token_claims() {
        let user = user_from_id_token(ID_TOKEN).unwrap();
        assert_eq!(user.sub, "110169484474386276334");
        assert_eq!(user.email, "ada@e18.us");
        assert_eq!(user.name, "Ada Lovelace");
        assert_eq!(user.picture.as_deref(), Some("https://lh3.googleusercontent.com/a/ada"));
    }

    #[test]
    fn empty_name_falls_back_to_email_and_blank_picture_is_absent() {
        let user = user_from_json(br#"{"sub":"abc","email":"a@b.c","name":"  ","picture":""}"#).unwrap();
        assert_eq!(user.name, "a@b.c");
        assert_eq!(user.picture, None);
        let user = user_from_json(br#"{"sub":"abc","email":"a@b.c","picture":null}"#).unwrap();
        assert_eq!(user.name, "a@b.c");
        assert!(user_from_json(br#"{"email":"a@b.c"}"#).is_err());
        assert!(user_from_id_token("not-a-jwt").is_err());
        assert!(user_from_id_token("a.b").is_err());
        assert!(user_from_id_token("a.%%% .c").is_err());
    }
}
