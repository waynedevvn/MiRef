//! One settings/theme/accent/auth fan-out for every live tab and window.
//!
//! The theme, accent colour, validated settings and signed-in account are device-global: every live
//! session must show the same values. Applying a change from inside each window's render path made
//! two windows fight over the global GPUI theme atomics — one applies light, the other re-applies
//! dark from its own stale `Core`, and each frame flips the other (`Theme::change` ping-pong).
//!
//! This module turns one configuration mutation into plain, ordered deliveries, computed outside
//! `render`:
//!
//! - [`ConfigFanout::publish`] applies only the settings keys the mutation changed onto the current
//!   configuration, so a session that edited from an older snapshot never reverts a newer sibling
//!   change; publishing the configuration that is already current delivers nothing,
//! - each live session receives at most one [`ConfigDelivery`] per mutation, carrying only the parts
//!   that differ from what that session already applied, and
//! - the global appearance is handed to the caller once in [`ConfigBatch::theme`]: the value is only
//!   present when it actually changes, so the host calls `Theme::change` once per user mutation
//!   instead of once per window per frame.
//!
//! It is a pure state machine: no `Core`, no GPUI, no drawing. The caller builds a [`ConfigChange`]
//! from the core that performed the mutation (and the settings it loaded before editing), persists
//! [`ConfigBatch::settings_json`] (the one merged result), and applies each delivery to its session.

use std::collections::BTreeMap;

use ref_core::auth::User;
use ref_core::settings::{Settings, Value};

use super::SessionId;

/// The device-global configuration every live session must show.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ConfigSnapshot {
    /// Canonical validated settings contents (stable key order, so equal settings compare equal).
    pub settings_json: String,
    /// Light Studio appearance is selected.
    pub light: bool,
    /// Accent colour hex (`#rrggbb`).
    pub accent: String,
    /// Signed-in account, `None` when signed out.
    pub auth: Option<User>,
    /// OAuth client id the account's ID tokens must carry, empty when sign-in is unconfigured.
    ///
    /// Two "signed out" states are not equal when one build has an OAuth client and the other does
    /// not, so the id is part of the snapshot and of every auth delivery.
    pub client_id: String,
}

impl ConfigSnapshot {
    /// Snapshot the parts of a validated settings catalog every window mirrors.
    pub fn from_settings(settings: &Settings, auth: Option<User>, client_id: impl Into<String>) -> Self {
        let light = settings.get("theme") == Some(&Value::Text("light".into()));
        let accent = match settings.get("accentColor") {
            Some(Value::Text(hex)) => hex.clone(),
            _ => String::new(),
        };
        Self { settings_json: settings.to_json(), light, accent, auth, client_id: client_id.into() }
    }

    /// What `applied` still misses from this configuration.
    fn patch(&self, applied: &ConfigSnapshot) -> ConfigPatch {
        ConfigPatch {
            settings_json: (self.settings_json != applied.settings_json).then(|| self.settings_json.clone()),
            light: (self.light != applied.light).then_some(self.light),
            accent: (self.accent != applied.accent).then(|| self.accent.clone()),
            auth: (self.auth != applied.auth || self.client_id != applied.client_id).then(|| AuthChange {
                user: self.auth.clone(),
                client_id: self.client_id.clone(),
            }),
        }
    }
}

/// One account report that a session has to apply.
///
/// The account and the client id travel together because [`ref_core::auth::apply_shared`] needs both
/// to decide whether a token is still valid: a client-id-only change must invalidate the token even
/// when the signed-in user did not change.
#[derive(Clone, Debug, PartialEq)]
pub struct AuthChange {
    /// Signed-in account, `None` when signed out.
    pub user: Option<User>,
    /// OAuth client id the account's ID tokens must carry.
    pub client_id: String,
}

/// One settings/auth mutation, authored by one live session.
///
/// `settings` carries only the keys the mutation changed (see [`ConfigChange::settings`]), so the
/// fan-out never replaces sibling values it merely had not seen yet. `base_version` is the
/// configuration version the publisher edited; newer configurations still merge key by key, and a
/// version from the future (an impossible state) is ignored.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ConfigChange {
    /// Configuration version the publisher had applied when it edited.
    pub base_version: u64,
    /// Only the settings keys this mutation changed, with their validated values.
    pub settings: BTreeMap<String, Value>,
    /// Account report; `None` when the mutation did not touch the account.
    pub auth: Option<AuthChange>,
}

impl ConfigChange {
    /// The keys `local` changed relative to `base`, with their validated values.
    pub fn settings(base: &Settings, local: &Settings) -> Self {
        let mut settings = BTreeMap::new();
        for key in local.changed_keys(base) {
            if let Some(value) = local.get(key) {
                settings.insert(key.to_owned(), value.clone());
            }
        }
        Self { base_version: 0, settings, auth: None }
    }

    /// An account change (sign-in, sign-out, or a new OAuth client id) at `base_version`.
    pub fn auth(base_version: u64, user: Option<User>, client_id: impl Into<String>) -> Self {
        Self { base_version, settings: BTreeMap::new(), auth: Some(AuthChange { user, client_id: client_id.into() }) }
    }

    /// Record which configuration version the publisher edited.
    pub fn at(mut self, base_version: u64) -> Self {
        self.base_version = base_version;
        self
    }

    /// Whether this mutation carries any value to apply.
    pub fn is_empty(&self) -> bool {
        self.settings.is_empty() && self.auth.is_none()
    }
}

/// What one session still has to apply from a [`ConfigSnapshot`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ConfigPatch {
    /// Full canonical settings, `None` when they did not change.
    pub settings_json: Option<String>,
    /// Appearance to switch to, `None` when unchanged.
    pub light: Option<bool>,
    /// Accent hex, `None` when unchanged.
    pub accent: Option<String>,
    /// Account/client-id change; `Some` means call `auth::apply_shared` with both values.
    pub auth: Option<AuthChange>,
}

impl ConfigPatch {
    /// Whether the delivery changes anything for the receiving session.
    pub fn is_empty(&self) -> bool {
        self.settings_json.is_none() && self.light.is_none() && self.accent.is_none() && self.auth.is_none()
    }
}

/// One configuration delivery for one live session.
#[derive(Clone, Debug, PartialEq)]
pub struct ConfigDelivery {
    /// Receiving session.
    pub session: SessionId,
    /// Configuration version this delivery carries.
    pub version: u64,
    /// The parts the session has not applied yet.
    pub patch: ConfigPatch,
}

/// The result of one configuration mutation.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ConfigBatch {
    /// Configuration version after the mutation (unchanged when it was a no-op).
    pub version: u64,
    /// The one canonical settings result to persist, merged with concurrent sibling edits.
    pub settings_json: String,
    /// One entry per live session that had not applied this configuration yet.
    pub deliveries: Vec<ConfigDelivery>,
    /// The single global appearance change the host applies once, outside `render`.
    pub theme: Option<bool>,
}

impl ConfigBatch {
    /// A no-op result carrying the still-current configuration.
    fn unchanged(version: u64, settings_json: &str) -> Self {
        Self { version, settings_json: settings_json.to_owned(), ..Self::default() }
    }
}

/// The device-global configuration and what each live session has already applied.
#[derive(Debug)]
pub struct ConfigFanout {
    current: ConfigSnapshot,
    /// Version of the current configuration; bumped once per effective mutation.
    version: u64,
    /// Global appearance the host has already applied, used to emit one theme change per mutation.
    applied_light: bool,
    /// Last configuration each live session applied.
    sessions: BTreeMap<SessionId, ConfigSnapshot>,
}

impl ConfigFanout {
    /// Start from the configuration the process launched with.
    pub fn new(initial: ConfigSnapshot) -> Self {
        Self {
            applied_light: initial.light,
            current: initial,
            version: 1,
            sessions: BTreeMap::new(),
        }
    }

    /// Current configuration version.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Configuration every session must show.
    pub fn current(&self) -> &ConfigSnapshot {
        &self.current
    }

    /// Register a live session and hand it the full current configuration once.
    ///
    /// A tab created after a mutation must not start with the launch configuration.
    pub fn register(&mut self, session: SessionId) -> ConfigDelivery {
        self.sessions.insert(session, self.current.clone());
        ConfigDelivery {
            session,
            version: self.version,
            patch: ConfigPatch {
                settings_json: Some(self.current.settings_json.clone()),
                light: Some(self.current.light),
                accent: Some(self.current.accent.clone()),
                auth: Some(AuthChange {
                    user: self.current.auth.clone(),
                    client_id: self.current.client_id.clone(),
                }),
            },
        }
    }

    /// Forget a closed session so it never receives another delivery.
    pub fn forget(&mut self, session: SessionId) -> bool {
        self.sessions.remove(&session).is_some()
    }

    /// Apply one configuration mutation and deliver the merged result once per live session.
    ///
    /// Only the keys carried by `change` are written over the current configuration, so two edits
    /// from the same base (one switches to light, the other changes the accent) both survive instead
    /// of the later publisher restoring its older copy of the other key. Publishing a configuration
    /// that is already effective is a no-op: no delivery, no global appearance change, no version
    /// bump. That is what stops two windows from echoing each other's applied theme back into the
    /// system.
    pub fn publish(&mut self, change: ConfigChange) -> ConfigBatch {
        // A version from the future cannot be merged meaningfully; ignore it rather than publish.
        if change.base_version > self.version || change.is_empty() {
            return ConfigBatch::unchanged(self.version, &self.current.settings_json);
        }
        let mut settings = Settings::from_json(&self.current.settings_json);
        for (key, value) in &change.settings {
            // Values are already validated by the publishing core; a damaged report still cannot
            // inject an unknown key or an out-of-range value into the device configuration.
            let _ = settings.set(key, value.clone());
        }
        let (auth, client_id) = match change.auth {
            Some(auth) => (auth.user, auth.client_id),
            None => (self.current.auth.clone(), self.current.client_id.clone()),
        };
        let merged = ConfigSnapshot::from_settings(&settings, auth, client_id);
        if merged == self.current {
            return ConfigBatch::unchanged(self.version, &self.current.settings_json);
        }
        self.current = merged;
        self.version += 1;
        let theme = (self.current.light != self.applied_light).then_some(self.current.light);
        if let Some(light) = theme {
            self.applied_light = light;
        }
        let current = self.current.clone();
        let version = self.version;
        let mut deliveries = Vec::new();
        for (session, applied) in self.sessions.iter_mut() {
            let patch = current.patch(applied);
            // Mark the session current even when it already matched: a later mutation then delivers
            // only what actually changed instead of the whole configuration again.
            *applied = current.clone();
            if !patch.is_empty() {
                deliveries.push(ConfigDelivery { session: *session, version, patch });
            }
        }
        ConfigBatch {
            version,
            settings_json: current.settings_json,
            deliveries,
            theme,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::Workspace;

    fn settings(theme: &str, accent: &str) -> Settings {
        let mut settings = Settings::new();
        settings.set("theme", Value::Text(theme.into())).unwrap();
        settings.set("accentColor", Value::Text(accent.into())).unwrap();
        settings
    }

    fn snapshot(theme: &str, accent: &str, auth: Option<User>, client_id: &str) -> ConfigSnapshot {
        ConfigSnapshot::from_settings(&settings(theme, accent), auth, client_id)
    }

    fn change(base: &Settings, theme: &str, accent: &str) -> ConfigChange {
        ConfigChange::settings(base, &settings(theme, accent))
    }

    #[test]
    fn two_windows_follow_one_theme_change_without_a_change_loop() {
        let mut sessions = Workspace::<&'static str>::new();
        let (a, b) = (sessions.new_session(), sessions.new_session());
        let dark = settings("dark", "#7c9cff");
        let mut fanout = ConfigFanout::new(snapshot("dark", "#7c9cff", None, "client"));
        assert_eq!(fanout.version(), 1);

        // Both windows join: each gets the launch configuration exactly once.
        assert_eq!(fanout.register(a).patch.light, Some(false));
        assert_eq!(fanout.register(b).version, 1);

        // One user mutation: one delivery per window and one global appearance change.
        let light = change(&dark, "light", "#7c9cff").at(1);
        let batch = fanout.publish(light.clone());
        assert_eq!(batch.version, 2);
        assert_eq!(batch.theme, Some(true), "the host switches the global theme exactly once");
        assert_eq!(batch.deliveries.len(), 2);
        assert!(batch.deliveries.iter().all(|delivery| delivery.patch.light == Some(true)));
        assert!(batch.deliveries.iter().all(|delivery| delivery.patch.settings_json.is_some()));
        assert_eq!(batch.deliveries.iter().map(|delivery| delivery.session).collect::<Vec<_>>(), vec![a, b]);
        assert!(batch.settings_json.contains("\"theme\":\"light\""), "the host persists the merged result");

        // A window reporting back what it applied is not a new mutation: no loop, no re-application.
        let echo = fanout.publish(light);
        assert_eq!(echo.version, 2);
        assert_eq!(echo.theme, None, "an unchanged theme never re-enters the global appearance");
        assert!(echo.deliveries.is_empty(), "an applied configuration is never delivered twice");

        // A settings-only change keeps the appearance untouched but still reaches both windows.
        let light_settings = settings("light", "#7c9cff");
        let batch = fanout.publish(change(&light_settings, "light", "#ff8800").at(2));
        assert_eq!(batch.version, 3);
        assert_eq!(batch.theme, None);
        assert_eq!(batch.deliveries.len(), 2);
        assert!(batch.deliveries.iter().all(|delivery| delivery.patch.light.is_none()));
        assert!(batch.deliveries.iter().all(|delivery| delivery.patch.accent.as_deref() == Some("#ff8800")));

        // Signing in reaches every live window once, with the client id that backs the account.
        let user = User { sub: "1".into(), email: "a@b.c".into(), name: "A".into(), picture: String::new() };
        let batch = fanout.publish(ConfigChange::auth(3, Some(user.clone()), "client"));
        assert_eq!(batch.deliveries.len(), 2);
        let expected = AuthChange { user: Some(user.clone()), client_id: "client".into() };
        assert!(batch.deliveries.iter().all(|delivery| delivery.patch.auth == Some(expected.clone())));

        // A closed window is never addressed again, and a new tab starts from the current values.
        assert!(fanout.forget(b));
        let batch = fanout.publish(ConfigChange::auth(4, None, "client"));
        assert_eq!(batch.deliveries.len(), 1);
        assert_eq!(batch.deliveries[0].session, a);
        assert_eq!(batch.deliveries[0].patch.auth, Some(AuthChange { user: None, client_id: "client".into() }));
        let c = sessions.new_session();
        let joined = fanout.register(c);
        assert_eq!(joined.patch.auth, Some(AuthChange { user: None, client_id: "client".into() }));
        assert_eq!(joined.patch.settings_json.as_deref(), Some(fanout.current().settings_json.as_str()));
    }

    #[test]
    fn a_stale_settings_edit_never_reverts_a_newer_sibling_change() {
        let mut sessions = Workspace::<&'static str>::new();
        let (a, b) = (sessions.new_session(), sessions.new_session());
        let base = settings("dark", "#7c9cff");
        let mut fanout = ConfigFanout::new(snapshot("dark", "#7c9cff", None, "client"));
        fanout.register(a);
        fanout.register(b);

        // A switches to light from the shared base.
        let batch = fanout.publish(change(&base, "light", "#7c9cff").at(1));
        assert_eq!(batch.theme, Some(true));
        assert_eq!(batch.version, 2);

        // B still holds the dark base it loaded before A's switch and changes only its accent.
        // Replacing the canonical snapshot would restore dark; merging the changed key keeps light.
        let accent_only = change(&base, "dark", "#ff8800").at(1);
        assert_eq!(
            accent_only.settings.keys().map(String::as_str).collect::<Vec<_>>(),
            vec!["accentColor"],
            "only the edited key is applied, never the publisher's stale theme"
        );
        let batch = fanout.publish(accent_only);
        assert_eq!(batch.version, 3);
        assert_eq!(batch.theme, None, "a stale publisher never flips the global appearance back");
        assert!(fanout.current().light, "the newer light selection survives");
        assert_eq!(fanout.current().accent, "#ff8800");
        assert!(batch.settings_json.contains("\"theme\":\"light\""));
        assert!(batch.settings_json.contains("\"accentColor\":\"#ff8800\""));
        assert!(batch.deliveries.iter().all(|delivery| delivery.patch.accent.as_deref() == Some("#ff8800")));
        assert!(
            batch.deliveries.iter().all(|delivery| delivery.patch.light.is_none()),
            "no window re-applies a theme that did not change"
        );

        // A second edit from the same base merges the same way, and a single-key no-op delivers none.
        assert!(fanout.publish(change(&base, "dark", "#ff8800").at(1)).deliveries.is_empty());
        assert_eq!(fanout.current().accent, "#ff8800");
    }

    #[test]
    fn a_client_id_only_change_reaches_siblings_with_the_same_user() {
        let mut sessions = Workspace::<&'static str>::new();
        let a = sessions.new_session();
        let b = sessions.new_session();
        let user = User { sub: "1".into(), email: "a@b.c".into(), name: "A".into(), picture: String::new() };
        let signed_in = snapshot("dark", "#7c9cff", Some(user.clone()), "client");
        let mut fanout = ConfigFanout::new(signed_in);
        fanout.register(a);
        fanout.register(b);

        // Same account, new OAuth client: the status and equality check still report the change.
        let batch = fanout.publish(ConfigChange::auth(1, Some(user.clone()), "other-client"));
        let expected = AuthChange { user: Some(user.clone()), client_id: "other-client".into() };
        assert_eq!(batch.deliveries.len(), 2, "a client-id-only change is not equal to the old state");
        assert!(batch.deliveries.iter().all(|delivery| delivery.patch.auth == Some(expected.clone())));
        assert_eq!(fanout.current().client_id, "other-client");

        // Reporting it again is a no-op, and the client id roundtrips in a new tab's full delivery.
        assert!(fanout.publish(ConfigChange::auth(2, Some(user.clone()), "other-client")).deliveries.is_empty());
        let joined = fanout.register(sessions.new_session());
        assert_eq!(joined.patch.auth, Some(expected));
    }
}
