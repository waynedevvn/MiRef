//! Google sign-in state. The shell runs the browser flow (`ref_auth` on desktop) and reports back;
//! the core keeps who is signed in and asks for ID tokens bound to this device for board access.
use crate::i18n::{tr, tr_key};
use crate::{Core, Effect};

/// The signed-in Google account.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct User {
    /// Google subject id.
    #[serde(default)]
    pub sub: String,
    /// Email, lower case.
    #[serde(default)]
    pub email: String,
    /// Display name.
    #[serde(default)]
    pub name: String,
    /// Photo URL, empty for none.
    #[serde(default)]
    pub picture: String,
}

/// What the shell's sign-in flow reports.
#[derive(Clone, PartialEq)]
pub enum In {
    /// Current account after start-up, sign-in or sign-out.
    Status {
        /// The account, `None` when signed out.
        user: Option<User>,
        /// The OAuth client id used to validate local ID tokens.
        client_id: String,
    },
    /// An ID token whose nonce is the one asked for in `Out::Token`.
    Token {
        /// The nonce it was requested with.
        nonce: String,
        /// The raw JWT.
        token: String,
    },
    /// No token without opening the browser (answer to `Out::TokenQuiet`).
    NoToken,
    /// Google's signing keys (the JSON body of `https://www.googleapis.com/oauth2/v3/certs`).
    Certs(Vec<u8>),
    /// Sign-in or a token request failed; shown to the user.
    Failed(String),
    /// Answer to `Out::AccountKey`: the account key this device stores for `sub`.
    AccountKey {
        /// Google account id the entry belongs to.
        sub: String,
        /// The key, `None` when this device has none.
        key: Option<[u8; 32]>,
        /// Generation of the key.
        key_gen: u32,
        /// The store failed.
        problem: Option<StoreProblem>,
    },
}

impl std::fmt::Debug for In {
    /// Never prints a token or a key.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            In::Status { user, .. } => write!(f, "Status(signed in: {})", user.is_some()),
            In::Token { .. } => f.write_str("Token(..)"),
            In::NoToken => f.write_str("NoToken"),
            In::Certs(bytes) => write!(f, "Certs({} bytes)", bytes.len()),
            In::Failed(error) => f.debug_tuple("Failed").field(error).finish(),
            In::AccountKey { key, key_gen, problem, .. } => {
                write!(f, "AccountKey(found: {}, gen {key_gen}, {problem:?})", key.is_some())
            }
        }
    }
}

/// Why the account key could not be read or stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoreProblem {
    /// This build has no key store (web).
    Unsupported,
    /// Anything else, without secrets.
    Other(String),
}

/// What to do with the stored account key of the signed-in account.
#[derive(Clone, PartialEq, Eq)]
pub enum KeyOp {
    /// Read it.
    Load,
    /// Answer with the stored key; make and store 32 random bytes only when there is none. The store does this as one
    /// step: two tabs that ask at once must get the same key.
    Create,
    /// Store this key.
    Store {
        /// The key.
        key: [u8; 32],
        /// Its generation.
        key_gen: u32,
    },
}

impl std::fmt::Debug for KeyOp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            KeyOp::Load => "Load",
            KeyOp::Create => "Create",
            KeyOp::Store { .. } => "Store(..)",
        })
    }
}

/// The account key (AK) of the signed-in account.
#[derive(Clone, PartialEq, Eq)]
pub struct AccountKey {
    /// 32 random bytes.
    pub key: [u8; 32],
    /// Generation, 1 in this version.
    pub key_gen: u32,
}

impl std::fmt::Debug for AccountKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "AccountKey(gen {})", self.key_gen)
    }
}

/// What the core asks the shell's sign-in flow to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Out {
    /// Report the current account (`In::Status`).
    Status,
    /// Open the browser sign-in.
    SignIn,
    /// Forget the account.
    SignOut,
    /// Get a fresh ID token with this nonce (`In::Token`).
    Token {
        /// Nonce Google signs into the token.
        nonce: String,
    },
    /// The same, only when the shell still has one: never opens the browser (`In::Token` or `In::NoToken`). For
    /// everything the user did not click.
    TokenQuiet {
        /// Nonce Google signs into the token.
        nonce: String,
    },
    /// Download Google's signing keys (`In::Certs`).
    FetchCerts,
    /// Cancel an in-progress browser sign-in flow and invalidate any pending state.
    CancelSignIn,
    /// Read, create or store this account's key on this device (`In::AccountKey`).
    AccountKey {
        /// What to do.
        op: KeyOp,
    },
}

/// Action to resume when the user explicitly clicks Retry after a sign-in failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RetryAction {
    Host(String),
    Link(String),
    /// Joins in the background that wait for a sign-in.
    Joins,
    SignIn,
}

/// Friendly message shown when Google OAuth credentials are absent in this build.
pub const UNCONFIGURED_MSG: &str = tr_key("Google sign-in is not configured in this build.");

/// Sign-in state kept by the core.
#[derive(Default)]
pub struct State {
    /// The signed-in account, if any.
    pub user: Option<User>,
    /// Whether the shell reported a configured OAuth client (`None` before initial `In::Status`).
    pub configured: Option<bool>,
    /// A sign-in is in progress.
    pub busy: bool,
    /// Last sign-in error, shown in Share, LAN, and the retryable error toast.
    pub error: String,
    /// Whether the user dismissed the floating sign-in failure toast.
    pub(crate) error_dismissed: bool,
    /// Pending user action to re-run when the user clicks Retry.
    pub(crate) retry: Option<RetryAction>,
    /// The account key; `Some` only while `akey` is `Ready` for the signed-in account.
    pub(crate) account_key: Option<AccountKey>,
}

fn same_account(a: &Option<User>, b: &Option<User>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a.email.eq_ignore_ascii_case(&b.email) && (a.sub.is_empty() || b.sub.is_empty() || a.sub == b.sub)
        }
        _ => false,
    }
}

/// The OAuth client id this core's ID tokens must carry (`""` when sign-in is unconfigured).
///
/// Part of the device-global auth state the workspace fans out: a client-id-only change must
/// invalidate every tab's token even when the signed-in account stays the same.
pub fn client_id(core: &Core) -> &str {
    &core.access.client_id
}

/// Start Google sign-in, optionally resuming board hosting once verified.
pub fn sign_in(core: &mut Core, resume_host: Option<String>) -> Vec<Effect> {
    cut!();
    if core.auth.busy {
        return vec![];
    }
    if core.auth.configured == Some(false) {
        let msg = tr(UNCONFIGURED_MSG).into_owned();
        core.auth.error = msg.clone();
        core.auth.error_dismissed = false;
        core.auth.retry = None;
        return vec![Effect::Error(msg), Effect::View];
    }
    if let Some(board) = resume_host.as_deref() {
        core.sync.auto_host_failed.remove(board);
    }
    core.access.resume_host = resume_host;
    core.access.resume_link = None;
    core.auth.busy = true;
    core.auth.error.clear();
    core.auth.error_dismissed = false;
    core.auth.retry = None;
    let node = core.device.node_id();
    core.access.token_asked = core.access.resume_host.is_some() && !node.is_empty();
    let out = if core.access.token_asked {
        Out::Token { nonce: crate::access::identity_nonce(&node) }
    } else {
        Out::SignIn
    };
    vec![Effect::Auth(out), Effect::View]
}

/// Drop everything one session started under the signed-in account.
///
/// A sign-out happens once per process but every live tab has its own sync memberships, pending
/// access requests and resumable share flows. Clearing them here (rather than only the displayed
/// profile) is what stops a sibling from keeping a board hosted or a share flow alive under an
/// account it no longer shows. The provider call and the user-facing notice stay with the tab that
/// ran the flow, so this returns only the transport effects the outgoing sessions need.
///
/// Returns the session effects and whether the tab was waiting for access (its board is gone).
fn clear_signed_out_session(core: &mut Core) -> (Vec<Effect>, bool) {
    let was_waiting = core.waiting_for_access();
    let active_boards: Vec<String> = core.sync.sessions.keys().cloned().collect();
    // A tab that never had an account (just opened) has nothing of one to forget.
    if core.auth.user.take().is_some() {
        crate::access::forget_all_waiting(core);
    }
    core.auth.busy = false;
    core.auth.error.clear();
    core.auth.error_dismissed = false;
    core.auth.retry = None;
    core.avatars.clear();
    core.avatar_requested.clear();
    core.access.token = None;
    core.access.token_asked = false;
    core.access.token_refused = false;
    core.access.sign_in.clear();
    core.access.pending_token = None;
    core.access.certs_in_flight = false;
    core.access.resume_host = None;
    core.access.resume_link = None;
    core.access.pending.clear();
    core.access.auto_open.clear();
    core.access.requests.clear();
    core.access.request_roles.clear();
    core.access.dismissed_alert.clear();
    core.access.share_board = None;
    crate::access::clear_session_state(core);
    core.popover = None;
    crate::access::drop_all_peer_tickets(core);
    let mut effects = Vec::new();
    for board in active_boards {
        let removed = core.sync.sessions.remove(&board);
        core.sync.auto_host_failed.remove(&board);
        if let Some(items_fx) = crate::sync::invalidate_removed_session_live(core, &board, removed) {
            effects.push(items_fx);
        }
        effects.push(Effect::Net(crate::net::Out::Leave { board }));
    }
    effects.extend(crate::akey::on_account(core));
    if was_waiting {
        if let Some(board) = core.board_id.clone() {
            crate::library::release_writer(core, &board);
        }
        core.board = None;
        core.board_id = None;
        core.selection.clear();
        if core.dialog == Some(crate::ui::Panel::Share) {
            core.dialog = None;
        }
        effects.push(Effect::BoardChanged);
    }
    (effects, was_waiting)
}

/// Cancel an in-progress Google sign-in so the user can retry (e.g. after dismissing a popup).
pub fn cancel_sign_in(core: &mut Core) -> Vec<Effect> {
    cut!();
    if !core.auth.busy {
        return vec![];
    }
    core.auth.busy = false;
    core.auth.error.clear();
    core.auth.error_dismissed = false;
    core.auth.retry = None;
    core.access.token_asked = false;
    core.access.pending_token = None;
    core.access.certs_in_flight = false;
    let mut effects = crate::akey::on_token_failed(core);
    effects.extend([Effect::Auth(Out::CancelSignIn), Effect::View]);
    effects
}

/// Sign out of the current Google account, clearing local tokens, active sessions, and pending share flows.
pub fn sign_out(core: &mut Core) -> Vec<Effect> {
    cut!();
    let mut effects = clear_signed_out_session(core).0;
    crate::access::clear_local_hd(core, true);
    crate::panels::toasts::push_notice(
        core,
        tr("Signed out"),
        tr("Sign in again to share or join boards."),
    );
    effects.push(Effect::Auth(Out::SignOut));
    effects.push(Effect::View);
    effects
}

/// Explicitly retry the sign-in or LAN sharing step that previously failed.
pub fn retry(core: &mut Core) -> Vec<Effect> {
    cut!();
    if core.auth.busy {
        return vec![];
    }
    core.auth.error.clear();
    core.auth.error_dismissed = false;
    match core.auth.retry.take() {
        Some(RetryAction::Host(board)) => {
            core.sync.auto_host_failed.remove(&board);
            crate::sync::host(core, &board)
        }
        Some(RetryAction::Link(link)) => crate::sync::open_link(core, &link),
        Some(RetryAction::Joins) => crate::access::require_token(core),
        Some(RetryAction::SignIn) | None => {
            if let Some(board) = core.board_id.clone()
                && core.sync.auto_host_failed.remove(&board)
            {
                return crate::sync::host(core, &board);
            }
            if core.auth.user.is_none() {
                sign_in(core, core.board_id.clone())
            } else if let Some(board) = core.board_id.clone() {
                crate::sync::host(core, &board)
            } else {
                vec![Effect::View]
            }
        }
    }
}

/// Apply what the sign-in flow reported.
pub fn on_auth(core: &mut Core, incoming: In) -> Vec<Effect> {
    cut!();
    let mut key_fx = Vec::new();
    let result = match incoming {
        In::AccountKey { sub, key, key_gen, problem } => {
            return crate::akey::on_key(core, &sub, key, key_gen, problem);
        }
        In::Status { user, client_id } => {
            // Someone else, or nobody, is signed in now: nothing the last account started may go on.
            let mut left = Vec::new();
            // Only the end of a sign-in started here goes on with what waits for it; the status every new tab asks
            // for must not open Google's page.
            let signing_in = core.auth.busy;
            if core.auth.user.is_some() && !same_account(&core.auth.user, &user) {
                left = clear_signed_out_session(core).0;
            }
            if !same_account(&core.auth.user, &user) || core.access.client_id != client_id {
                core.access.token = None;
                core.access.pending_token = None;
            }
            core.auth.configured = Some(!client_id.is_empty());
            core.auth.user = user;
            core.access.client_id = client_id;
            // A token is on its way (a board link opened in a new tab): its answer continues the join.
            let asked = core.access.token_asked && core.auth.busy;
            core.auth.busy = asked;
            core.auth.error.clear();
            core.auth.error_dismissed = false;
            if signing_in { core.access.token_refused = false; }
            let mut key_fx = left;
            key_fx.extend(crate::akey::on_account(core));
            if core.auth.user.is_none() {
                core.avatars.clear();
                core.avatar_requested.clear();
                if !asked {
                    core.access.resume_host = None;
                    core.access.resume_link = None;
                }
                core.auth.retry = None;
                crate::access::clear_local_hd(core, true);
                let mut effects = key_fx;
                effects.push(Effect::View);
                return effects;
            }
            crate::access::load_local_hd(core);
            let mut extra = key_fx;
            if let Some(u) = &core.auth.user {
                let pic = u.picture.clone();
                core.queue_avatar_fetch(&pic, &mut extra);
            }
            if let Some(board) = core.access.resume_host.clone()
                && crate::access::has_device_access(core, &board)
            {
                core.access.resume_host = None;
                let mut effects = crate::sync::host(core, &board);
                effects.extend(extra);
                return effects;
            }
            if !asked && (core.access.resume_host.is_some() || core.access.resume_link.is_some()
                || (signing_in && crate::access::joins_wait_for_sign_in(core)))
            {
                let mut effects = crate::access::require_token(core);
                effects.extend(extra);
                return effects;
            }
            // Signed in elsewhere: a token the shell still holds continues the joins here, without any page.
            if !asked && !core.access.token_refused && core.access.token.is_none()
                && crate::access::joins_wait_for_sign_in(core)
            {
                let nonce = crate::access::identity_nonce(&core.device.node_id());
                extra.push(Effect::Auth(Out::TokenQuiet { nonce }));
            }
            extra.push(Effect::View);
            Ok(extra)
        }
        In::Token { nonce, token } => {
            core.access.token_asked = false;
            core.access.token_refused = false;
            if nonce != crate::access::identity_nonce(&core.device.node_id()) {
                Err(anyhow::anyhow!("{}", tr("Token belongs to another device")))
            } else {
                core.access.pending_token = Some(token);
                finish_token(core)
            }
        }
        In::Certs(bytes) => crate::access::receive_certs(core, &bytes).and_then(|mut effects| {
            if core.access.pending_token.is_some() { effects.extend(finish_token(core)?); }
            effects.extend(crate::akey::on_certs(core));
            Ok(effects)
        }),
        In::NoToken => return crate::akey::on_token_failed(core),
        In::Failed(error) => {
            core.access.token_asked = false;
            if core.access.certs_in_flight || core.access.pending_token.is_some() {
                core.access.certs_in_flight = false;
                core.access.certs_fetch_failed = true;
            }
            core.access.pending_token = None;
            key_fx = crate::akey::on_token_failed(core);
            Err(anyhow::anyhow!(error))
        }
    };
    match result {
        Ok(effects) => effects,
        Err(error) => {
            core.auth.busy = false;
            core.auth.error = error.to_string();
            core.auth.error_dismissed = false;
            if let Some(board) = core.access.resume_host.take() {
                core.sync.auto_host_failed.insert(board.clone());
                core.auth.retry = Some(RetryAction::Host(board));
            } else if let Some(link) = core.access.resume_link.take() {
                core.auth.retry = Some(RetryAction::Link(link));
            } else if crate::access::joins_wait_for_sign_in(core) {
                core.auth.retry = Some(RetryAction::Joins);
            } else if let Some(board) = core.board_id.clone()
                && !core.sync.sessions.contains_key(&board)
                && crate::sync::config(core, &board).lan
            {
                core.sync.auto_host_failed.insert(board.clone());
                core.auth.retry = Some(RetryAction::Host(board));
            } else {
                core.auth.retry = Some(RetryAction::SignIn);
            }
            key_fx.extend([Effect::Error(core.auth.error.clone()), Effect::View]);
            key_fx
        }
    }
}

/// Mirror the account another tab reported, without starting a second sign-in flow.
///
/// The desktop workspace runs the browser flow once per process and fans the result out to every
/// live session. This applies the presentation state — who is signed in, the client id and the
/// token invalidation an account change implies — plus the per-session cleanup of what the previous
/// account had started, so Share, LAN, sync memberships and pending share flows agree across tabs.
/// The provider `Out::SignOut` call and the "Signed out" toast stay with the tab that ran the flow.
///
/// Returns no effects when the session already shows that account and client id, so one mutation is
/// applied once.
pub fn apply_shared(core: &mut Core, user: Option<User>, client_id: &str) -> Vec<Effect> {
    cut!();
    let configured = Some(!client_id.is_empty());
    if core.auth.user == user && core.access.client_id == client_id && core.auth.configured == configured {
        return vec![];
    }
    if !same_account(&core.auth.user, &user) {
        // A different account: drop this tab's memberships, pending requests and resumable flows so
        // it can never keep sharing or hosting under the account it no longer shows.
        let mut effects = clear_signed_out_session(core).0;
        core.access.client_id = client_id.to_owned();
        core.auth.configured = configured;
        core.auth.user = user;
        if core.auth.user.is_none() {
            crate::access::clear_local_hd(core, true);
        } else {
            crate::access::load_local_hd(core);
        }
        effects.extend(crate::akey::on_account(core));
        effects.push(Effect::View);
        return effects;
    }
    if core.access.client_id != client_id {
        core.access.token = None;
        core.access.pending_token = None;
    }
    core.access.client_id = client_id.to_owned();
    core.auth.configured = configured;
    core.auth.user = user;
    core.auth.busy = false;
    core.auth.error.clear();
    core.auth.error_dismissed = false;
    if core.auth.user.is_none() {
        core.avatars.clear();
        core.avatar_requested.clear();
        core.auth.retry = None;
        crate::access::clear_local_hd(core, true);
    } else {
        crate::access::load_local_hd(core);
    }
    vec![Effect::View]
}

fn finish_token(core: &mut Core) -> anyhow::Result<Vec<Effect>> {
    let Some(token) = core.access.pending_token.clone() else { return Ok(vec![]); };
    match crate::access::verify_local_identity(core, &token) {
        Ok(user) => {
            if core.auth.user.as_ref().is_some_and(|u| u.email.to_lowercase() != user.email) {
                anyhow::bail!("{}", tr("Google account changed; sign in again"));
            }
            let pic = user.picture.clone();
            core.auth.user = Some(user);
            core.access.token = Some(token);
            core.access.pending_token = None;
            core.auth.busy = false;
            core.auth.error.clear();
            core.auth.error_dismissed = false;
            core.auth.retry = None;
            let mut effects = vec![Effect::View];
            core.queue_avatar_fetch(&pic, &mut effects);
            // Signing in from Share brings a token and no `Status`.
            effects.extend(crate::akey::on_account(core));
            effects.extend(crate::akey::on_token(core));
            effects.extend(crate::access::continue_joins(core));
            if let Some(link) = core.access.resume_link.take() {
                core.access.resume_host = None;
                effects.extend(crate::sync::open_link(core, &link));
            } else if let Some(board) = core.access.resume_host.take() {
                effects.extend(crate::sync::host(core, &board));
            }
            Ok(effects)
        }
        Err(error) if error.to_string() == "Unknown Google signing key" => {
            core.auth.busy = false;
            let effects = crate::access::fetch_certs_for_sign_in(core);
            if effects.is_empty() && !core.access.certs_in_flight {
                core.access.pending_token = None;
                return Err(error);
            }
            Ok(effects)
        }
        Err(error) => {
            core.access.pending_token = None;
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Event;

    #[test]
    fn applying_a_shared_account_updates_a_sibling_once_without_a_second_flow() {
        let (mut core, _store, _now) = crate::library::tests::setup();
        // A sibling tab: the lead runs the account key.
        crate::hub::on_in(&mut core, crate::hub::In::Role { lead: false, others: false, open: vec![] });
        let user = User { sub: "1".into(), email: "a@b.c".into(), name: "A".into(), picture: String::new() };

        let effects = apply_shared(&mut core, Some(user.clone()), "client");
        assert_eq!(effects, vec![Effect::View]);
        assert_eq!(core.auth.user.as_ref(), Some(&user));
        assert_eq!(core.auth.configured, Some(true));
        assert!(
            !effects.iter().any(|effect| matches!(effect, Effect::Auth(_))),
            "a sibling never starts its own browser flow"
        );

        // A second report of the same account is a no-op: one mutation, one application.
        assert!(apply_shared(&mut core, Some(user.clone()), "client").is_empty());

        // A client-id change invalidates this tab's token without resuming the flow elsewhere.
        core.access.token = Some("token".into());
        assert_eq!(apply_shared(&mut core, Some(user), "other-client"), vec![Effect::View]);
        assert_eq!(core.access.token, None);

        // Signing out clears the profile state of every tab too.
        core.avatars.insert("u".into(), "p".into());
        assert_eq!(apply_shared(&mut core, None, "client"), vec![Effect::View]);
        assert!(core.auth.user.is_none());
        assert!(core.avatars.is_empty());
        assert!(apply_shared(&mut core, None, "client").is_empty());
    }

    #[test]
    fn a_late_sign_in_reannounces_the_presence_name_comments_use() {
        let (mut core, _store, _now) = crate::library::tests::setup();
        core.sync.started = true;
        // The LAN session started before the keychain answered, so it announced the guest nickname
        // while comments already read the live identity.
        assert_eq!(crate::sync::local_peer_user(&core).name, "Guest TEST");

        let state = core.ui_state(false, false);
        let user = User { sub: "sub-1".into(), email: "linh@example.com".into(), name: "Linh Google".into(), picture: String::new() };
        let effects = core.dispatch(Event::Auth(In::Status { user: Some(user.clone()), client_id: "client".into() }), &state);
        assert_eq!(crate::sync::local_peer_user(&core).name, "Linh Google", "presence follows the signed-in name");
        assert!(
            effects.iter().any(|effect| matches!(
                effect,
                Effect::Net(crate::net::Out::UpdateUser { user }) if user.name == "Linh Google"
            )),
            "the peer already in the session is told, not only the next session: {effects:?}"
        );

        // A report that does not change the identity re-announces nothing.
        let effects = core.dispatch(Event::Auth(In::Status { user: Some(user), client_id: "client".into() }), &state);
        assert!(
            !effects.iter().any(|effect| matches!(effect, Effect::Net(crate::net::Out::UpdateUser { .. }))),
            "{effects:?}"
        );
    }

    #[test]
    fn a_sibling_leaves_its_shared_boards_and_flows_when_the_account_signs_out() {
        use std::collections::BTreeMap;

        let (mut core, _store, _now) = crate::library::tests::setup();
        // A sibling tab: the lead runs the account key.
        crate::hub::on_in(&mut core, crate::hub::In::Role { lead: false, others: false, open: vec![] });
        let user = User { sub: "1".into(), email: "a@b.c".into(), name: "A".into(), picture: String::new() };
        assert_eq!(apply_shared(&mut core, Some(user.clone()), "client"), vec![Effect::View]);

        // This tab hosts two boards and has a pending request plus a resumable share flow.
        core.board_id = Some("board-a".into());
        core.sync.sessions.insert("board-a".into(), Default::default());
        core.sync.sessions.insert("board-b".into(), Default::default());
        core.sync.auto_host_failed.insert("board-a".into());
        core.access.resume_host = Some("board-a".into());
        core.access.resume_link = Some("miref://join/secret".into());
        core.access.share_board = Some("board-a".into());
        core.access.request_roles.insert("board-a/node".into(), crate::access::Role::Editor);
        core.access.requests.insert(
            "board-a".into(),
            BTreeMap::from([(
                "peer".into(),
                crate::access::Request {
                    node: "peer".into(),
                    user: user.clone(),
                    link: None,
                    verified: true,
                },
            )]),
        );

        // The workspace fans one sign-out out to every sibling; the provider call stays with the
        // tab that ran the flow, so this tab only leaves its own sessions.
        let effects = apply_shared(&mut core, None, "client");
        assert!(core.auth.user.is_none());
        assert!(core.sync.sessions.is_empty(), "a signed-out tab never keeps hosting a board");
        assert!(core.sync.auto_host_failed.is_empty());
        assert!(core.access.resume_host.is_none(), "a resumable host flow dies with the account");
        assert!(core.access.resume_link.is_none(), "a resumable join flow dies with the account");
        assert!(core.access.share_board.is_none());
        assert!(core.access.requests.is_empty(), "a signed-out tab shows no pending access requests");
        assert!(core.access.request_roles.is_empty());
        let leaves = effects.iter().filter(|effect| matches!(effect, Effect::Net(crate::net::Out::Leave { .. }))).count();
        assert_eq!(leaves, 2, "each hosted board leaves its session: {effects:?}");
        assert!(
            !effects.iter().any(|effect| matches!(effect, Effect::Auth(_))),
            "the process signs out of the provider once, from the flow tab"
        );
        assert_eq!(effects.last(), Some(&Effect::View));
        assert!(apply_shared(&mut core, None, "client").is_empty(), "one mutation applies once");

        // Switching accounts is the same cleanup: the previous account's memberships go too.
        assert_eq!(apply_shared(&mut core, Some(user), "client"), vec![Effect::View]);
        core.sync.sessions.insert("board-a".into(), Default::default());
        let other = User { sub: "2".into(), email: "b@c.d".into(), name: "B".into(), picture: String::new() };
        let effects = apply_shared(&mut core, Some(other.clone()), "client");
        assert_eq!(core.auth.user.as_ref(), Some(&other));
        assert!(core.sync.sessions.is_empty(), "the previous account's hosted boards are dropped");
        assert!(effects.iter().any(|effect| matches!(effect, Effect::Net(crate::net::Out::Leave { .. }))));
    }
}
