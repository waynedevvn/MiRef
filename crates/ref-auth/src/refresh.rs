//! When to spend the Google refresh token.
//!
//! Access tokens last about an hour. Refresh when 60 seconds or less remain.
//! Google usually omits `refresh_token` on later grants; the one we sent stays current.
//! A non-empty `refresh_token` in the body replaces it.

pub(crate) const REFRESH_MARGIN_SECS: i64 = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RefreshDecision {
    UseCached,
    Refresh,
}

/// `access_exp` and `now_unix` are unix seconds.
pub(crate) fn refresh_decision(access_exp: i64, now_unix: i64) -> RefreshDecision {
    if access_exp.saturating_sub(now_unix) > REFRESH_MARGIN_SECS {
        RefreshDecision::UseCached
    } else {
        RefreshDecision::Refresh
    }
}

/// What to do with the refresh token after a successful token response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RefreshStore {
    /// Google returned a new refresh token. Persist this one.
    Rotated(String),
    /// No successor in the body. Keep the refresh token we already stored.
    Unchanged,
}

pub(crate) fn refresh_store(returned_refresh: Option<&str>) -> RefreshStore {
    match returned_refresh.map(str::trim).filter(|s| !s.is_empty()) {
        Some(token) => RefreshStore::Rotated(token.to_string()),
        None => RefreshStore::Unchanged,
    }
}

/// New access expiry. `expires_in` is seconds from now.
pub(crate) fn access_expiry(now_unix: i64, expires_in: i64) -> i64 {
    now_unix.saturating_add(expires_in)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refreshes_at_sixty_seconds_remaining_not_before() {
        let now = 1_700_000_000;
        assert_eq!(refresh_decision(now + 61, now), RefreshDecision::UseCached);
        assert_eq!(refresh_decision(now + 60, now), RefreshDecision::Refresh);
        assert_eq!(refresh_decision(now, now), RefreshDecision::Refresh);
        assert_eq!(refresh_decision(now - 5, now), RefreshDecision::Refresh);
        // A backwards clock must not panic and must not look "fresh".
        assert_eq!(refresh_decision(i64::MIN, i64::MAX), RefreshDecision::Refresh);
    }

    #[test]
    fn omitted_refresh_token_is_kept() {
        assert_eq!(refresh_store(None), RefreshStore::Unchanged);
        assert_eq!(refresh_store(Some("  ")), RefreshStore::Unchanged);
        assert_eq!(refresh_store(Some("next")), RefreshStore::Rotated("next".into()));
        assert_eq!(access_expiry(100, 3600), 3700);
        assert_eq!(access_expiry(i64::MAX, 5), i64::MAX);
    }
}
