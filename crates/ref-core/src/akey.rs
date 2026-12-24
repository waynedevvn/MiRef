//! The account key (AK) of the signed-in Google account: made on the first device, passed to a new device by one
//! that has it, or typed from the recovery code (docs/plans/2026-12-16-devsync.md §2.2).

use crate::auth::{self, AccountKey, KeyOp, StoreProblem};
use crate::hub::{self, Cmd};
use crate::{Core, Effect, access, net, sync};
use ref_keep::wire::{self, FromKeeper, ToKeeper};
use ref_keep::{keys, DEVICE_ASK_TTL_MS, MAX_DEVICE_ANS_BYTES, MAX_DEVICE_REQ_BYTES};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const KEY_FILE: &str = "sync/account-key.json";
/// The Google id the keeper knows this device for: the next connection needs no token.
const SEEN_FILE: &str = "sync/account-seen";
const CODE_CONTEXT: &str = "miref-account recovery code v1";
const ID_CONTEXT: &str = "miref-account key id v1";
const DEVICE_CODE_CONTEXT: &str = "miref-device-add code v1";
const ASK_SIGN: &[u8] = b"miref-device-add v1\0";
const ANSWER_SIGN: &[u8] = b"miref-device-add answer v1\0";
/// A request is held for the user only while its token is this young.
const TOKEN_MAX_AGE_S: i64 = 3600;
const MAX_HELD: usize = 3;
/// How `access` says that the token is signed with a Google key this device does not have yet.
const UNKNOWN_CERT: &str = "Unknown Google signing key";
const MAX_RAW: usize = 8;
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// Where this device stands with the account key.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum KeyState {
    /// Signed out, or this build cannot keep a key.
    #[default]
    Off,
    /// Reading the key store or the keeper's register.
    Checking,
    /// `core.auth.account_key` is set.
    Ready,
    /// Waiting for another device to add this one.
    Asking {
        /// The eight digits both devices show.
        code: String,
        /// Time left for the request.
        left_ms: u64,
    },
    /// Waiting for the user or the connection.
    Problem(KeyProblem),
}

/// Why there is no key yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyProblem {
    Offline,
    Unsupported,
    /// "Not my device" was pressed on the other device.
    Refused,
    /// Nobody answered in time.
    Expired,
    /// The keeper's limit of requests.
    TooMany,
    /// The Google sign-in is too old to ask with; only a click may open the browser.
    SignIn,
    Other(String),
}

/// What is wrong with a typed recovery code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodeError {
    /// The check does not match.
    Typo,
    /// A good code of another account or an older key.
    OtherKey,
    /// The account's key id is not known yet, so the code cannot be checked: it must not be stored.
    NotConnected,
}

/// A checked request of another device of this account to be added.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddRequest {
    pub id: [u8; 16],
    pub name: String,
    /// The asking device's code.
    pub code: String,
    pub left_ms: u64,
    /// Another open request has the same code: neither may be approved.
    pub clash: bool,
}

/// What every tab shows (copied from the lead core, see `hub`). Panel tests fill it by hand.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct View {
    pub(crate) state: KeyState,
    pub(crate) requests: Vec<AddRequest>,
    pub(crate) code_saved: bool,
    /// Key id the keeper has for this account, to check a typed code in any tab.
    pub(crate) registered: Option<[u8; 8]>,
}

/// Account key state kept by the core. Anything only the lead needs goes beside `view`.
///
/// No derived `Debug`: it holds the key, tokens and answers.
#[derive(Default)]
pub struct State {
    pub(crate) view: View,
    /// Google account the rest of this state belongs to.
    sub: String,
    /// The key store answered `Load`.
    loaded: bool,
    /// The key store entry, or a key made here that is not yet registered. Not the same as `auth.account_key`.
    stored: Option<([u8; 32], u32)>,
    /// `stored` was made on this device a moment ago.
    created: bool,
    /// `stored` came from another device or a typed code: the user has a way back to it already.
    received: bool,
    up: bool,
    verified: bool,
    /// The user clicked: a token may be asked for in the browser.
    clicked: bool,
    /// What went out as `Account` on this connection ([`RESUMED`]: `AccountResume`).
    sent_token: Option<String>,
    rejected: Option<String>,
    reasked: bool,
    /// A fresh ID token was asked for and has not come yet.
    token_wanted: bool,
    /// The last one failed (a closed browser page, no network): only a click or a new connection asks again.
    token_failed: bool,
    /// When to ask the keeper again after it refused something for the moment.
    retry_at: Option<u64>,
    reg: Reg,
    creating: bool,
    storing: Option<([u8; 32], u32)>,
    /// The step of the register in flight.
    writing: Option<(u32, [u8; 8])>,
    reading: bool,
    /// Why there is no key; kept until "Ask again".
    problem: Option<KeyProblem>,
    ask: Option<Ask>,
    held: Vec<Held>,
    raw: Vec<Incoming>,
    /// An answer that waits for new Google keys: the keeper sends each answer once.
    late_answer: Option<([u8; 16], [u8; 32], Vec<u8>)>,
    /// Requests the user decided on, waiting for a fresh token.
    answering: Vec<([u8; 16], bool)>,
    /// Encoded frames that wait for the connection to be signed in.
    outbox: Vec<Vec<u8>>,
    last_tick: u64,
    /// Tests have no default keeper.
    #[cfg(test)]
    test_keeper: Option<String>,
}

impl State {
    /// A tab that does not lead keeps the view only.
    pub(crate) fn set_follower(&mut self, sub: &str) {
        #[cfg(test)]
        let test_keeper = self.test_keeper.take();
        *self = State { sub: sub.to_owned(), ..State::default() };
        #[cfg(test)]
        {
            self.test_keeper = test_keeper;
        }
    }
}

/// Stands in for the token when the device signed in by `AccountResume`.
const RESUMED: &str = "resumed";

/// Wait before asking a keeper again that could not answer.
const RETRY_MS: u64 = 60_000;

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Reg {
    #[default]
    Unknown,
    /// The keeper's register: none, or `(gen, key id)`.
    Known(Option<(u32, [u8; 8])>),
}

/// This device's open request.
struct Ask {
    id: [u8; 16],
    expires: u64,
    /// The request is made once a token is here, and sent once the connection is verified.
    req: Option<Vec<u8>>,
    sent: bool,
    /// The registered key at the time of asking.
    kid: [u8; 8],
}

/// A request of another device that passed every check.
struct Held {
    id: [u8; 16],
    name: String,
    code: String,
    node: [u8; 32],
    expires: u64,
}

/// A request as the keeper passed it on, not checked yet.
struct Incoming {
    id: [u8; 16],
    node: [u8; 32],
    req: Vec<u8>,
    expires: u64,
}

#[derive(Serialize, Deserialize)]
struct Req {
    v: u8,
    id: String,
    node: String,
    name: String,
    token: String,
    sig: String,
}

#[derive(Serialize, Deserialize)]
struct Ans {
    v: u8,
    id: String,
    node: String,
    token: String,
    #[serde(rename = "gen")]
    key_gen: u32,
    wrap: String,
    sig: String,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct FileEntry {
    #[serde(rename = "gen")]
    key_gen: u32,
    kid: String,
    code_saved: bool,
}

pub fn state(core: &Core) -> KeyState {
    core.akey.view.state.clone()
}

/// The connection without a board is signed in at the keeper.
pub fn account_ok(core: &Core) -> bool {
    core.akey.up && core.akey.verified
}

/// The keeper wants a Google token and only a click can get one.
pub(crate) fn needs_sign_in(core: &Core) -> bool {
    let st = &core.akey;
    st.problem == Some(KeyProblem::SignIn) || (st.up && !st.verified && st.token_failed)
}

/// This device showed the keeper a token of the signed-in account before, so it signs in there without one.
pub(crate) fn remembered(core: &Core) -> bool {
    let sub = signed_in_sub(core);
    !sub.is_empty() && core.store.read(SEEN_FILE).is_some_and(|b| b == sub.as_bytes())
}

pub(crate) fn remember(core: &Core, known: bool) {
    cut!();
    let sub = if known { signed_in_sub(core) } else { String::new() };
    if core.store.read(SEEN_FILE).unwrap_or_default() != sub.as_bytes() {
        let _ = core.store.write(SEEN_FILE, sub.as_bytes());
    }
}

/// "Ask again", or "Add this device": may open the browser when Google's answer is too old.
pub fn request_key(core: &mut Core) -> Vec<Effect> {
    cut!();
    if let Some(fx) = hub::forward(core, Cmd::RequestKey) {
        return fx;
    }
    core.akey.clicked = true;
    start(core)
}

/// Start over from reading the key store.
pub(crate) fn start(core: &mut Core) -> Vec<Effect> {
    cut!();
    let sub = signed_in_sub(core);
    if sub.is_empty() {
        return reset(core);
    }
    let mut fx = Vec::new();
    if core.akey.sub != sub {
        fx.extend(reset(core));
        core.akey.sub = sub.clone();
    }
    let st = &mut core.akey;
    st.problem = None;
    st.loaded = false;
    st.reg = Reg::Unknown;
    st.reading = false;
    st.writing = None;
    st.creating = false;
    st.storing = None;
    st.created = false;
    st.token_wanted = false;
    st.token_failed = false;
    st.retry_at = None;
    st.late_answer = None;
    // The transport reports the connection again, also when it is up already.
    st.up = false;
    fx.extend(take_back(core));
    if core.auth.account_key.is_none() {
        set_state(core, KeyState::Checking, &mut fx);
    }
    fx.push(Effect::Auth(auth::Out::AccountKey { op: KeyOp::Load }));
    if let Some(addr) = keeper_addr(core) {
        fx.push(Effect::Net(net::Out::KeepAccount { addr: Some(addr) }));
    }
    fx.extend(advance(core));
    fx
}

/// Use a typed recovery code.
///
/// The code is checked here, in any tab; only a good one goes to the lead.
pub fn enter_code(core: &mut Core, code: &str) -> Result<Vec<Effect>, CodeError> {
    let (key, key_gen) = decode_code(code)?;
    match core.akey.view.registered {
        None => return Err(CodeError::NotConnected),
        Some(kid) if kid != key_id(&key, key_gen) => return Err(CodeError::OtherKey),
        Some(_) => {}
    }
    if let Some(fx) = hub::forward(core, Cmd::EnterCode(code.to_owned())) {
        return Ok(fx);
    }
    if core.auth.account_key.is_some() || core.akey.sub.is_empty() {
        return Ok(Vec::new());
    }
    core.akey.storing = Some((key, key_gen));
    core.akey.problem = None;
    let mut fx = take_back(core);
    fx.push(Effect::Auth(auth::Out::AccountKey { op: KeyOp::Store { key, key_gen } }));
    fx.push(Effect::View);
    Ok(fx)
}

pub fn requests(core: &Core) -> Vec<AddRequest> {
    cut!();
    core.akey.view.requests.clone()
}

/// Add the asking device: the key goes to it, sealed.
pub fn approve(core: &mut Core, id: [u8; 16]) -> Vec<Effect> {
    cut!();
    if let Some(fx) = hub::forward(core, Cmd::Approve(id)) {
        return fx;
    }
    // Two requests with one code: neither may be added.
    if core.akey.view.requests.iter().any(|r| r.id == id && r.clash) {
        return Vec::new();
    }
    answer(core, id, true)
}

pub fn refuse(core: &mut Core, id: [u8; 16]) -> Vec<Effect> {
    cut!();
    if let Some(fx) = hub::forward(core, Cmd::Refuse(id)) {
        return fx;
    }
    answer(core, id, false)
}

/// The recovery code (64 characters, no spaces) while the key is here.
pub fn recovery_code(core: &Core) -> Option<String> {
    cut!();
    core.auth.account_key.as_ref().map(|k| encode_code(&k.key, k.key_gen))
}

pub fn code_saved(core: &Core) -> bool {
    core.akey.view.code_saved
}

pub fn mark_code_saved(core: &mut Core) -> Vec<Effect> {
    cut!();
    if let Some(fx) = hub::forward(core, Cmd::MarkCodeSaved) {
        return fx;
    }
    core.akey.view.code_saved = true;
    if let Some(k) = core.auth.account_key.clone() {
        save_file(core, &k, true);
    }
    vec![Effect::View]
}

/// First 8 bytes of the key id: which key is the account's, without telling the key.
pub fn key_id(key: &[u8; 32], key_gen: u32) -> [u8; 8] {
    let mut input = [0u8; 36];
    input[..32].copy_from_slice(key);
    input[32..].copy_from_slice(&key_gen.to_be_bytes());
    let h = blake3::derive_key(ID_CONTEXT, &input);
    h[..8].try_into().expect("8 of 32")
}

/// The eight digits two devices show when one is added, as "1234 5678".
pub fn device_code(node: &[u8; 32], sub: &str) -> String {
    let mut input = node.to_vec();
    input.extend_from_slice(sub.as_bytes());
    let h = blake3::derive_key(DEVICE_CODE_CONTEXT, &input);
    let n = u64::from_be_bytes(h[..8].try_into().expect("8 of 32")) % 100_000_000;
    format!("{:04} {:04}", n / 10_000, n % 10_000)
}

fn code_check(bytes: &[u8]) -> [u8; 3] {
    blake3::derive_key(CODE_CONTEXT, bytes)[..3].try_into().expect("3 of 32")
}

/// `0x01 ‖ gen ‖ key ‖ check[3]` in Crockford base32.
pub(crate) fn encode_code(key: &[u8; 32], key_gen: u32) -> String {
    let mut bytes = Vec::with_capacity(40);
    bytes.push(1);
    bytes.extend_from_slice(&key_gen.to_be_bytes());
    bytes.extend_from_slice(key);
    let check = code_check(&bytes);
    bytes.extend_from_slice(&check);
    let (mut out, mut acc, mut bits) = (String::with_capacity(64), 0u32, 0u32);
    for b in bytes {
        acc = (acc << 8) | b as u32;
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(ALPHABET[((acc >> bits) & 31) as usize] as char);
        }
        acc &= (1 << bits) - 1;
    }
    out
}

/// Read a typed code: case, spaces and dashes do not matter; O reads as 0 and I, L as 1.
pub(crate) fn decode_code(text: &str) -> Result<([u8; 32], u32), CodeError> {
    let (mut out, mut acc, mut bits) = (Vec::with_capacity(40), 0u32, 0u32);
    let mut count = 0usize;
    for c in text.chars().filter(|c| !c.is_whitespace() && *c != '-') {
        let c = match c.to_ascii_uppercase() {
            'O' => '0',
            'I' | 'L' => '1',
            other => other,
        };
        let v = ALPHABET.iter().position(|a| *a as char == c).ok_or(CodeError::Typo)? as u32;
        count += 1;
        acc = (acc << 5) | v;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
        acc &= (1 << bits) - 1;
    }
    if count != 64 || out.len() != 40 || acc != 0 || out[0] != 1 || code_check(&out[..37]) != out[37..] {
        return Err(CodeError::Typo);
    }
    let key_gen = u32::from_be_bytes(out[1..5].try_into().expect("4 bytes"));
    Ok((out[5..37].try_into().expect("32 bytes"), key_gen))
}

// ---------- the state machine ----------

fn signed_in_sub(core: &Core) -> String {
    core.auth.user.as_ref().map(|u| u.sub.clone()).unwrap_or_default()
}

fn keeper_addr(core: &Core) -> Option<String> {
    #[cfg(test)]
    if core.akey.test_keeper.is_some() {
        return core.akey.test_keeper.clone();
    }
    sync::default_keeper(core)
}

fn send(msg: &ToKeeper) -> Vec<Effect> {
    wire::encode(msg).map(|frame| vec![Effect::Net(net::Out::KeepAccountSend { frame })]).unwrap_or_default()
}

fn set_state(core: &mut Core, state: KeyState, fx: &mut Vec<Effect>) {
    if core.akey.view.state != state {
        core.akey.view.state = state;
        fx.push(Effect::View);
    }
}

/// Everything back to "signed out": no key in the core, no connection, an empty view.
fn reset(core: &mut Core) -> Vec<Effect> {
    let signed_out = core.akey.up && signed_in_sub(core).is_empty();
    let had = core.akey.view != View::default() || core.auth.account_key.is_some() || core.akey.up;
    let keeps = core.akey.up || !core.akey.sub.is_empty();
    #[cfg(test)]
    let test_keeper = core.akey.test_keeper.take();
    core.akey = State::default();
    #[cfg(test)]
    {
        core.akey.test_keeper = test_keeper;
    }
    core.auth.account_key = None;
    let mut fx = Vec::new();
    if signed_in_sub(core).is_empty() {
        remember(core, false);
    }
    if signed_out {
        // The keeper forgets this device too.
        fx.extend(send(&ToKeeper::AccountResume { sub: String::new() }));
    }
    if keeps {
        fx.push(Effect::Net(net::Out::KeepAccount { addr: None }));
    }
    if had {
        fx.push(Effect::View);
    }
    fx
}

/// The signed-in account may have changed (sign-in, sign-out, another account).
pub(crate) fn on_account(core: &mut Core) -> Vec<Effect> {
    cut!();
    let sub = signed_in_sub(core);
    if sub.is_empty() {
        if hub::leads(core) {
            return reset(core);
        }
        return hub::forget(core, "");
    }
    if !hub::leads(core) {
        return if core.akey.sub == sub { Vec::new() } else { hub::forget(core, &sub) };
    }
    // The same account signed in again: that is the fresh token a waiting device needs.
    if core.akey.sub == sub && !needs_sign_in(core) {
        return Vec::new();
    }
    start(core)
}

/// A fresh Google ID token for this device is here (`In::Token`).
pub(crate) fn on_token(core: &mut Core) -> Vec<Effect> {
    cut!();
    if !hub::leads(core) || !std::mem::take(&mut core.akey.token_wanted) {
        return Vec::new();
    }
    core.akey.token_failed = false;
    let Some(token) = core.access.token.clone() else { return Vec::new() };
    let mut fx = Vec::new();
    if core.akey.up && core.akey.sent_token.is_none() {
        core.akey.sent_token = Some(token.clone());
        fx.extend(send(&ToKeeper::Account { token: token.clone() }));
    }
    let node = core.device.node_id();
    if let Some(ask) = core.akey.ask.as_mut().filter(|a| a.req.is_none()) {
        let name = core.device.machine_name();
        let id = hex(&ask.id);
        let mut bytes = ASK_SIGN.to_vec();
        bytes.extend_from_slice(&ask.id);
        bytes.extend_from_slice(blake3::hash(name.as_bytes()).as_bytes());
        bytes.extend_from_slice(blake3::hash(token.as_bytes()).as_bytes());
        let sig = core.device.sign(&bytes);
        let req = Req { v: 1, id, node, name, token: token.clone(), sig };
        let ask = core.akey.ask.as_mut().expect("checked above");
        ask.req = serde_json::to_vec(&req).ok().filter(|b| b.len() <= MAX_DEVICE_REQ_BYTES);
        if ask.req.is_none() {
            core.akey.ask = None;
            core.akey.problem = Some(KeyProblem::Other(plain("The request is too large")));
        }
    }
    fx.extend(build_answers(core, &token));
    fx.extend(advance(core));
    fx
}

/// The token asked for did not come. Nothing asks again by itself: that could open the browser over and over.
pub(crate) fn on_token_failed(core: &mut Core) -> Vec<Effect> {
    cut!();
    if !std::mem::take(&mut core.akey.token_wanted) {
        return Vec::new();
    }
    core.akey.token_failed = true;
    // The requests stay listed, so the user can press Add again.
    core.akey.answering.clear();
    if core.auth.account_key.is_none() {
        core.akey.ask = None;
        core.akey.problem = Some(KeyProblem::SignIn);
    }
    advance(core)
}

/// The answers the user chose, now with a fresh token of this device.
fn build_answers(core: &mut Core, token: &str) -> Vec<Effect> {
    let Some(key) = core.auth.account_key.clone() else {
        core.akey.answering.clear();
        return Vec::new();
    };
    let node = core.device.node_id();
    for (id, add) in std::mem::take(&mut core.akey.answering) {
        let Some(pos) = core.akey.held.iter().position(|h| h.id == id) else { continue };
        let clash = core.akey.view.requests.iter().any(|r| r.id == id && r.clash);
        if add && clash {
            continue;
        }
        let held = core.akey.held.remove(pos);
        let wrap: Vec<u8> = if add {
            match keys::seal(&held.node, &id, key.key_gen, &key.key) {
                Ok(w) => w.to_vec(),
                Err(_) => continue,
            }
        } else {
            Vec::new()
        };
        let mut signed = ANSWER_SIGN.to_vec();
        signed.extend_from_slice(&id);
        signed.extend_from_slice(&held.node);
        signed.extend_from_slice(&key.key_gen.to_be_bytes());
        signed.extend_from_slice(&wrap);
        let ans = Ans {
            v: 1,
            id: hex(&id),
            node: node.clone(),
            token: token.to_owned(),
            key_gen: key.key_gen,
            wrap: hex(&wrap),
            sig: core.device.sign(&signed),
        };
        if let Ok(ans) = serde_json::to_vec(&ans)
            && ans.len() <= MAX_DEVICE_ANS_BYTES
            && let Ok(frame) = wire::encode(&ToKeeper::DeviceAnswer { id, ans })
        {
            core.akey.outbox.push(frame);
        }
    }
    Vec::new()
}

fn plain(s: &'static str) -> String {
    // Problems carry plain English for logs; the panel words each `KeyProblem` itself.
    s.to_owned()
}

/// The keeper connection without a board is up (again): sign in, then read the register.
pub(crate) fn on_up(core: &mut Core) -> Vec<Effect> {
    cut!();
    if !hub::leads(core) || core.akey.sub.is_empty() {
        return Vec::new();
    }
    let st = &mut core.akey;
    st.up = true;
    st.verified = false;
    st.sent_token = None;
    st.reasked = false;
    st.reg = Reg::Unknown;
    st.reading = false;
    st.writing = None;
    st.token_failed = false;
    st.retry_at = None;
    if matches!(st.problem, Some(KeyProblem::Offline | KeyProblem::Other(_))) {
        st.problem = None;
    }
    // The keeper lists the open requests again after a connect.
    st.held.clear();
    st.raw.clear();
    if let Some(ask) = st.ask.as_mut() {
        ask.sent = false;
    }
    advance(core)
}

/// The key store answered.
pub(crate) fn on_key(
    core: &mut Core,
    sub: &str,
    key: Option<[u8; 32]>,
    key_gen: u32,
    problem: Option<StoreProblem>,
) -> Vec<Effect> {
    cut!();
    let mut fx = Vec::new();
    if !hub::leads(core) || sub.is_empty() || core.akey.sub != sub {
        return fx;
    }
    let st = &mut core.akey;
    let fail = |st: &mut State, p: &StoreProblem| {
        st.problem = Some(match p {
            StoreProblem::Unsupported => KeyProblem::Unsupported,
            StoreProblem::Other(m) => KeyProblem::Other(m.clone()),
        });
    };
    // `Create` always answers with the stored key (an existing entry wins) and `Store` with the key it stored, or a
    // problem. Any other answer belongs to an earlier `Load` and changes nothing here.
    if st.creating {
        match (key, &problem) {
            (Some(k), None) => {
                st.creating = false;
                st.stored = Some((k, key_gen));
                st.created = true;
                st.received = false;
            }
            (_, Some(p)) => {
                st.creating = false;
                fail(st, p);
            }
            (None, None) => return fx,
        }
    } else if let Some((want, want_gen)) = st.storing {
        match (key, &problem) {
            (Some(k), None) if k == want && key_gen == want_gen => {
                st.storing = None;
                st.stored = Some((k, key_gen));
                st.created = false;
                st.received = true;
            }
            (_, Some(p)) => {
                st.storing = None;
                fail(st, p);
            }
            _ => return fx,
        }
    } else if !st.loaded {
        st.loaded = true;
        match (key, &problem) {
            (_, Some(p)) => fail(st, p),
            (Some(k), None) => st.stored = Some((k, key_gen)),
            (None, None) => st.stored = None,
        }
    }
    fx.extend(advance(core));
    fx.push(Effect::View);
    fx
}

/// Google's keys arrived: look at the requests and the answer that waited for them.
pub(crate) fn on_certs(core: &mut Core) -> Vec<Effect> {
    cut!();
    if !hub::leads(core) {
        return Vec::new();
    }
    let mut fx = Vec::new();
    if let Some((id, from, bytes)) = core.akey.late_answer.take() {
        fx.extend(on_answer(core, id, from, &bytes));
    }
    if !core.akey.raw.is_empty() {
        fx.extend(advance(core));
    }
    fx
}

/// Once a second: time left, expiry.
pub(crate) fn tick(core: &mut Core) -> Vec<Effect> {
    cut!();
    if !hub::leads(core) {
        return Vec::new();
    }
    let now = core.device.now_ms();
    let st = &core.akey;
    let retry = st.retry_at.is_some_and(|at| now >= at);
    if st.ask.is_none() && st.held.is_empty() && st.raw.is_empty() && !retry {
        return Vec::new();
    }
    if st.last_tick != 0 && now.saturating_sub(st.last_tick) < 1000 {
        return Vec::new();
    }
    core.akey.last_tick = now;
    let mut fx = Vec::new();
    if retry {
        let st = &mut core.akey;
        st.retry_at = None;
        st.reading = false;
        st.sent_token = st.sent_token.take().filter(|_| st.verified);
        st.rejected = None;
        if matches!(st.problem, Some(KeyProblem::Other(_))) {
            st.problem = None;
        }
    }
    if core.akey.late_answer.is_some() {
        fx.extend(access::fetch_certs(core));
    }
    if core.akey.ask.as_ref().is_some_and(|a| now >= a.expires) {
        fx.extend(take_back(core));
        core.akey.problem = Some(KeyProblem::Expired);
    }
    core.akey.held.retain(|h| now < h.expires);
    fx.extend(advance(core));
    fx
}

/// Drop this device's open request, telling the keeper when it knows of it.
fn take_back(core: &mut Core) -> Vec<Effect> {
    match core.akey.ask.take() {
        // Not known to the keeper, or the connection is gone: it ends by itself.
        Some(ask) if ask.sent => send(&ToKeeper::DeviceAsk { id: ask.id, req: Vec::new() }),
        _ => Vec::new(),
    }
}

/// Bring everything as far as it can go with what is known now. Safe to call again.
fn advance(core: &mut Core) -> Vec<Effect> {
    let mut fx = Vec::new();
    let sub = signed_in_sub(core);
    if !hub::leads(core) || sub.is_empty() || core.akey.sub != sub {
        return fx;
    }
    if let Some(problem) = core.akey.problem.clone() {
        set_state(core, KeyState::Problem(problem), &mut fx);
        return fx;
    }
    if !core.akey.loaded {
        return fx;
    }
    let now = core.device.now_ms();
    // Sign in at the keeper.
    if core.akey.up && !core.akey.verified && core.akey.sent_token.is_none() && remembered(core) {
        core.akey.sent_token = Some(RESUMED.to_owned());
        fx.extend(send(&ToKeeper::AccountResume { sub: sub.clone() }));
    } else if core.akey.up && !core.akey.verified && core.akey.sent_token.is_none() {
        let usable = core.access.token.clone().filter(|t| core.akey.rejected.as_ref() != Some(t));
        match usable {
            Some(token) => {
                core.akey.sent_token = Some(token.clone());
                fx.extend(send(&ToKeeper::Account { token }));
            }
            None if !core.akey.token_failed => fx.extend(want_token(core)),
            None => {}
        }
    }
    if core.akey.verified && core.akey.reg == Reg::Unknown && !core.akey.reading {
        core.akey.reading = true;
        fx.extend(send(&ToKeeper::KeyReg { base: 0, r#gen: 0, kid: [0; 8] }));
    }
    match core.akey.reg {
        Reg::Unknown => {
            // Not reachable: a key in the store is good enough (the register is checked when the keeper is back).
            if !core.akey.up
                && let Some((key, key_gen)) = core.akey.stored
            {
                fx.extend(make_ready(core, key, key_gen));
            } else if !core.akey.up && core.auth.account_key.is_none() && core.akey.storing.is_none() {
                set_state(core, KeyState::Problem(KeyProblem::Offline), &mut fx);
            } else if core.auth.account_key.is_none() && core.akey.ask.is_none() {
                set_state(core, KeyState::Checking, &mut fx);
            }
        }
        Reg::Known(None) => match core.akey.stored {
            Some((key, key_gen)) => {
                if core.akey.writing.is_none() && core.akey.verified {
                    let kid = key_id(&key, key_gen);
                    core.akey.writing = Some((key_gen, kid));
                    fx.extend(send(&ToKeeper::KeyReg { base: 0, r#gen: key_gen, kid }));
                }
            }
            None => {
                if !core.akey.creating && core.akey.storing.is_none() {
                    core.akey.creating = true;
                    fx.push(Effect::Auth(auth::Out::AccountKey { op: KeyOp::Create }));
                }
            }
        },
        Reg::Known(Some((reg_gen, kid))) => {
            let matches = core.akey.stored.filter(|(k, g)| *g == reg_gen && key_id(k, *g) == kid);
            core.akey.view.registered = Some(kid);
            if let Some((key, key_gen)) = matches {
                fx.extend(make_ready(core, key, key_gen));
            } else {
                // The registered key wins: this device does not use another one.
                if core.auth.account_key.take().is_some() {
                    fx.push(Effect::View);
                }
                if core.akey.storing.is_none() && core.akey.ask.is_none() {
                    fx.extend(start_ask(core, kid, now));
                }
            }
        }
    }
    if let Reg::Known(r) = core.akey.reg {
        core.akey.view.registered = r.map(|(_, kid)| kid);
    }
    fx.extend(flush(core));
    fx.extend(process_incoming(core));
    refresh_view(core, &mut fx);
    fx
}

fn want_token(core: &mut Core) -> Vec<Effect> {
    let node = core.device.node_id();
    if core.akey.token_wanted || node.is_empty() || core.auth.user.is_none() {
        return Vec::new();
    }
    core.akey.token_wanted = true;
    let nonce = access::identity_nonce(&node);
    let clicked = std::mem::take(&mut core.akey.clicked);
    vec![Effect::Auth(if clicked { auth::Out::Token { nonce } } else { auth::Out::TokenQuiet { nonce } })]
}

fn make_ready(core: &mut Core, key: [u8; 32], key_gen: u32) -> Vec<Effect> {
    let mut fx = Vec::new();
    let ak = AccountKey { key, key_gen };
    if core.auth.account_key.as_ref() != Some(&ak) {
        core.auth.account_key = Some(ak.clone());
        let kid = hex(&key_id(&key, key_gen));
        let sub = core.akey.sub.clone();
        let saved = match read_file(core).get(&sub) {
            Some(e) if e.kid == kid && e.key_gen == key_gen => e.code_saved,
            // Nobody has seen the code of a key that was made here, also when the app closed in between.
            _ => core.akey.received,
        };
        core.akey.view.code_saved = saved;
        save_file(core, &ak, saved);
        fx.push(Effect::View);
    }
    core.akey.created = false;
    core.akey.ask = None;
    core.akey.problem = None;
    set_state(core, KeyState::Ready, &mut fx);
    fx
}

fn read_file(core: &Core) -> BTreeMap<String, FileEntry> {
    core.store.read(KEY_FILE).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// Never the key: its generation, its id and whether the code was saved.
fn save_file(core: &Core, key: &AccountKey, code_saved: bool) {
    let mut file = read_file(core);
    file.insert(
        core.akey.sub.clone(),
        FileEntry { key_gen: key.key_gen, kid: hex(&key_id(&key.key, key.key_gen)), code_saved },
    );
    if let Ok(bytes) = serde_json::to_vec(&file) {
        let _ = core.store.write(KEY_FILE, &bytes);
    }
}

fn start_ask(core: &mut Core, kid: [u8; 8], now: u64) -> Vec<Effect> {
    let node = core.device.node_id();
    let Some(node_bytes) = access::node_key(&node) else {
        core.akey.problem = Some(KeyProblem::Other(plain("This device has no key")));
        return Vec::new();
    };
    let mut id = [0u8; 16];
    id.copy_from_slice(&keys::random32()[..16]);
    core.akey.ask = Some(Ask { id, expires: now + DEVICE_ASK_TTL_MS, req: None, sent: false, kid });
    let code = device_code(&node_bytes, &core.akey.sub);
    core.akey.view.state = KeyState::Asking { code, left_ms: DEVICE_ASK_TTL_MS };
    let mut fx = want_token(core);
    fx.push(Effect::View);
    fx
}

/// Everything waiting for the connection to be signed in.
fn flush(core: &mut Core) -> Vec<Effect> {
    let mut fx = Vec::new();
    if !core.akey.verified {
        return fx;
    }
    for frame in std::mem::take(&mut core.akey.outbox) {
        fx.push(Effect::Net(net::Out::KeepAccountSend { frame }));
    }
    if let Some(ask) = core.akey.ask.as_mut()
        && !ask.sent
        && let Some(req) = ask.req.clone()
    {
        ask.sent = true;
        fx.extend(send(&ToKeeper::DeviceAsk { id: ask.id, req }));
    }
    fx
}

fn refresh_view(core: &mut Core, fx: &mut Vec<Effect>) {
    let now = core.device.now_ms();
    let mut requests: Vec<AddRequest> = core
        .akey
        .held
        .iter()
        .map(|h| AddRequest {
            id: h.id,
            name: h.name.clone(),
            code: h.code.clone(),
            left_ms: h.expires.saturating_sub(now),
            clash: false,
        })
        .collect();
    let codes: Vec<String> = requests.iter().map(|r| r.code.clone()).collect();
    for r in &mut requests {
        r.clash = codes.iter().filter(|c| **c == r.code).count() > 1;
    }
    if core.akey.view.requests != requests {
        core.akey.view.requests = requests;
        fx.push(Effect::View);
    }
    if core.auth.account_key.is_none()
        && core.akey.problem.is_none()
        && let Some(ask) = &core.akey.ask
        && let Some(node) = access::node_key(&core.device.node_id())
    {
        let state = KeyState::Asking { code: device_code(&node, &core.akey.sub), left_ms: ask.expires.saturating_sub(now) };
        if core.akey.view.state != state {
            core.akey.view.state = state;
            fx.push(Effect::View);
        }
    }
}

// ---------- the asking side: answers ----------

fn on_answer(core: &mut Core, id: [u8; 16], from: [u8; 32], bytes: &[u8]) -> Vec<Effect> {
    // Every failure leaves the request open: the device may be asked again, a real answer may still come.
    let Some(ask) = core.akey.ask.as_ref() else { return Vec::new() };
    if ask.id != id || core.auth.account_key.is_some() || bytes.len() > MAX_DEVICE_ANS_BYTES {
        return Vec::new();
    }
    let kid = ask.kid;
    let Ok(ans) = serde_json::from_slice::<Ans>(bytes) else { return Vec::new() };
    let Some(a_node) = access::node_key(&ans.node) else { return Vec::new() };
    if a_node != from || ans.v != 1 || unhex::<16>(&ans.id) != Some(id) {
        return Vec::new();
    }
    let Some(my_node) = access::node_key(&core.device.node_id()) else { return Vec::new() };
    let wrap = if ans.wrap.is_empty() { Vec::new() } else { unhex_vec(&ans.wrap).unwrap_or_default() };
    if ans.wrap.is_empty() != wrap.is_empty() || !(wrap.is_empty() || wrap.len() == 80) {
        return Vec::new();
    }
    let mut signed = ANSWER_SIGN.to_vec();
    signed.extend_from_slice(&id);
    signed.extend_from_slice(&my_node);
    signed.extend_from_slice(&ans.key_gen.to_be_bytes());
    signed.extend_from_slice(&wrap);
    if !access::verify_node_signature(&ans.node, &signed, &ans.sig) {
        return Vec::new();
    }
    let verified = match access::verify_peer_identity(core, &ans.token, &ans.node) {
        Ok(v) => v,
        Err(e) if e.to_string() == UNKNOWN_CERT => {
            core.akey.late_answer = Some((id, from, bytes.to_vec()));
            return access::fetch_certs(core);
        }
        Err(_) => return Vec::new(),
    };
    if verified.user.sub.is_empty() || verified.user.sub != core.akey.sub {
        return Vec::new();
    }
    let mut fx = Vec::new();
    if wrap.is_empty() {
        fx.extend(take_back(core));
        core.akey.problem = Some(KeyProblem::Refused);
        fx.extend(advance(core));
        return fx;
    }
    let sealed: [u8; 80] = wrap.try_into().expect("80 bytes");
    let device = &core.device;
    let Ok(key) = keys::open_with_dh(&my_node, |e| device.dh(e), &id, ans.key_gen, &sealed) else { return Vec::new() };
    if key_id(&key, ans.key_gen) != kid {
        return Vec::new();
    }
    core.akey.ask = None;
    core.akey.storing = Some((key, ans.key_gen));
    fx.push(Effect::Auth(auth::Out::AccountKey { op: KeyOp::Store { key, key_gen: ans.key_gen } }));
    fx.push(Effect::View);
    fx
}

// ---------- the answering side ----------

fn answer(core: &mut Core, id: [u8; 16], add: bool) -> Vec<Effect> {
    if !core.akey.held.iter().any(|h| h.id == id) || core.auth.account_key.is_none() {
        return Vec::new();
    }
    core.akey.answering.retain(|(i, _)| *i != id);
    core.akey.answering.push((id, add));
    core.akey.clicked = true;
    // A quiet token request still out may never come back: the click asks again, out loud.
    core.akey.token_wanted = false;
    // The answer carries a fresh token of this device.
    let mut fx = want_token(core);
    fx.push(Effect::View);
    fx
}

// ---------- keeper frames ----------

/// Take the `KeyReg` and `Device*` frames; `None`: not one of ours.
pub(crate) fn on_frame(core: &mut Core, msg: &FromKeeper) -> Option<Vec<Effect>> {
    cut!();
    match msg {
        FromKeeper::Account { ok, why } => Some(on_account_frame(core, *ok, *why)),
        FromKeeper::KeyReg { why, r#gen: key_gen, kid } => Some(on_key_reg(core, *why, *key_gen, *kid)),
        FromKeeper::DeviceAck { id, why, left_ms } => Some(on_ack(core, *id, *why, *left_ms)),
        FromKeeper::DeviceAsk { id, node, req, left_ms } => Some(on_request(core, *id, *node, req, *left_ms)),
        FromKeeper::DeviceAnswer { id, from, ans } => Some(if hub::leads(core) { on_answer(core, *id, *from, ans) } else { Vec::new() }),
        FromKeeper::DeviceGone { id } => {
            core.akey.held.retain(|h| h.id != *id);
            core.akey.raw.retain(|r| r.id != *id);
            let mut fx = Vec::new();
            refresh_view(core, &mut fx);
            Some(fx)
        }
        _ => None,
    }
}

fn on_account_frame(core: &mut Core, ok: bool, why: u8) -> Vec<Effect> {
    if !hub::leads(core) || !core.akey.up {
        return Vec::new();
    }
    let mut fx = Vec::new();
    if ok {
        core.akey.verified = true;
        core.akey.reasked = false;
        remember(core, true);
    } else if matches!(why, wire::REASON_BUSY | wire::REASON_RATE_LIMITED) {
        // Says nothing about the account: the same again later.
        core.akey.verified = false;
        keeper_failed(core, "The keeper is busy");
    } else {
        core.akey.verified = false;
        remember(core, false);
        let resumed = core.akey.sent_token.as_deref() == Some(RESUMED);
        if let Some(token) = core.akey.sent_token.take().filter(|_| !resumed) {
            core.akey.rejected = Some(token);
        }
        if resumed {
            // Not known there any more: `advance` goes on with a token.
        } else if !std::mem::replace(&mut core.akey.reasked, true) {
            fx.extend(want_token(core));
        } else {
            // Wait with a token in hand, so that `advance` does not ask for another one right away.
            core.akey.sent_token = core.akey.rejected.clone();
            keeper_failed(core, "The keeper did not accept the Google sign-in");
        }
    }
    fx.extend(advance(core));
    fx
}

/// The keeper refused for the moment. A device with the key goes on with it; both ask again after a while.
fn keeper_failed(core: &mut Core, what: &'static str) {
    core.akey.retry_at = Some(core.device.now_ms() + RETRY_MS);
    if core.auth.account_key.is_none() {
        core.akey.problem = Some(KeyProblem::Other(plain(what)));
    }
}

fn on_key_reg(core: &mut Core, why: u8, key_gen: u32, kid: [u8; 8]) -> Vec<Effect> {
    if !hub::leads(core) {
        return Vec::new();
    }
    let stored = if key_gen == 0 { None } else { Some((key_gen, kid)) };
    let st = &mut core.akey;
    if let Some(wrote) = st.writing.take() {
        match why {
            wire::REASON_OK => st.reg = Reg::Known(Some(wrote)),
            wire::REASON_STALE_REV => {
                // Another device was first. The key made here is not the account's.
                if st.created {
                    st.stored = None;
                    st.created = false;
                }
                st.reg = Reg::Known(stored);
            }
            _ => {
                // Read the register again later; `reading` keeps `advance` from doing it now.
                st.reg = Reg::Unknown;
                st.reading = true;
                keeper_failed(core, "The keeper did not take the key");
            }
        }
    } else if st.reading {
        if why == wire::REASON_OK {
            st.reading = false;
            st.reg = Reg::Known(stored);
        } else {
            keeper_failed(core, "The keeper could not be asked for the key");
        }
    } else {
        return Vec::new();
    }
    advance(core)
}

fn on_ack(core: &mut Core, id: [u8; 16], why: u8, left_ms: u64) -> Vec<Effect> {
    if !hub::leads(core) {
        return Vec::new();
    }
    let now = core.device.now_ms();
    let Some(ask) = core.akey.ask.as_mut().filter(|a| a.id == id) else { return Vec::new() };
    match why {
        wire::REASON_OK => ask.expires = now + left_ms.min(DEVICE_ASK_TTL_MS),
        wire::REASON_RATE_LIMITED | wire::REASON_OVER_LIMIT => {
            core.akey.ask = None;
            core.akey.problem = Some(KeyProblem::TooMany);
        }
        _ => {
            core.akey.ask = None;
            core.akey.problem = Some(KeyProblem::Other(plain("The keeper did not take the request")));
        }
    }
    advance(core)
}

/// A device of this account asks to be added.
fn on_request(core: &mut Core, id: [u8; 16], node: [u8; 32], req: &[u8], left_ms: u64) -> Vec<Effect> {
    if !hub::leads(core) {
        return Vec::new();
    }
    let now = core.device.now_ms();
    if req.len() > MAX_DEVICE_REQ_BYTES {
        return Vec::new();
    }
    core.akey.raw.retain(|r| r.id != id);
    core.akey.raw.push(Incoming { id, node, req: req.to_vec(), expires: now + left_ms.min(DEVICE_ASK_TTL_MS) });
    if core.akey.raw.len() > MAX_RAW {
        core.akey.raw.remove(0);
    }
    advance(core)
}

enum Verdict {
    Held(Held),
    Drop,
    NeedCerts,
}

/// Check the requests that came in, once this device is ready with the registered key.
fn process_incoming(core: &mut Core) -> Vec<Effect> {
    let mut fx = Vec::new();
    let ready = matches!(core.akey.reg, Reg::Known(Some((g, kid)))
        if core.auth.account_key.as_ref().is_some_and(|k| k.key_gen == g && key_id(&k.key, g) == kid));
    if !ready || core.akey.raw.is_empty() {
        return fx;
    }
    let raw = std::mem::take(&mut core.akey.raw);
    let mut waiting = Vec::new();
    for item in raw {
        match check_request(core, &item) {
            Verdict::Held(h) => {
                core.akey.held.retain(|x| x.id != h.id);
                if core.akey.held.len() < MAX_HELD {
                    core.akey.held.push(h);
                }
            }
            Verdict::Drop => {}
            Verdict::NeedCerts => waiting.push(item),
        }
    }
    // Throttled there; the tick comes back here while something waits.
    if !waiting.is_empty() {
        fx.extend(access::fetch_certs(core));
    }
    core.akey.raw = waiting;
    fx
}

/// Step 3 of 2.2, in order; each failure drops the request without a prompt.
fn check_request(core: &Core, item: &Incoming) -> Verdict {
    let now = core.device.now_ms();
    if now >= item.expires {
        return Verdict::Drop;
    }
    let Ok(req) = serde_json::from_slice::<Req>(&item.req) else { return Verdict::Drop };
    if req.v != 1 || unhex::<16>(&req.id) != Some(item.id) || req.name.len() > 256 {
        return Verdict::Drop;
    }
    // 1. the keeper's node is the one inside
    if access::node_key(&req.node) != Some(item.node) {
        return Verdict::Drop;
    }
    // 2. the device signature over id, name and token
    let mut signed = ASK_SIGN.to_vec();
    signed.extend_from_slice(&item.id);
    signed.extend_from_slice(blake3::hash(req.name.as_bytes()).as_bytes());
    signed.extend_from_slice(blake3::hash(req.token.as_bytes()).as_bytes());
    if !access::verify_node_signature(&req.node, &signed, &req.sig) {
        return Verdict::Drop;
    }
    // 3. Google's signature, our client id, the nonce of THAT device
    let verified = match access::verify_peer_identity(core, &req.token, &req.node) {
        Ok(v) => v,
        Err(e) if e.to_string() == UNKNOWN_CERT => return Verdict::NeedCerts,
        Err(_) => return Verdict::Drop,
    };
    // 4. the same account, and a token of the last hour
    if verified.user.sub.is_empty() || verified.user.sub != core.akey.sub {
        return Verdict::Drop;
    }
    let age = (now / 1000) as i64 - verified.iat;
    if age > TOKEN_MAX_AGE_S {
        return Verdict::Drop;
    }
    let name: String = req.name.chars().filter(|c| !c.is_control()).take(64).collect();
    Verdict::Held(Held {
        id: item.id,
        name: if name.trim().is_empty() { plain("Another device") } else { name },
        code: device_code(&item.node, &core.akey.sub),
        node: item.node,
        expires: item.expires,
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex_vec(text: &str) -> Option<Vec<u8>> {
    if text.len() % 2 != 0 || !text.is_ascii() {
        return None;
    }
    (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok()).collect()
}

fn unhex<const N: usize>(text: &str) -> Option<[u8; N]> {
    unhex_vec(text)?.try_into().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access::tests::token_claims;
    use crate::{Device, Event, Store};
    use ed25519_dalek::{Signer, SigningKey};
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    const NOW: u64 = 1_000_100_000;

    #[derive(Clone, Default)]
    struct Memory(Rc<RefCell<BTreeMap<String, Vec<u8>>>>);
    impl Store for Memory {
        fn read(&self, name: &str) -> Option<Vec<u8>> {
            self.0.borrow().get(name).cloned()
        }
        fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
            self.0.borrow_mut().insert(name.into(), bytes.into());
            Ok(())
        }
    }

    struct TestDevice([u8; 32], Rc<Cell<u64>>);
    impl Device for TestDevice {
        fn now_ms(&self) -> u64 {
            self.1.get()
        }
        fn node_id(&self) -> String {
            hex(SigningKey::from_bytes(&self.0).verifying_key().as_bytes())
        }
        fn sign(&self, bytes: &[u8]) -> String {
            hex(&SigningKey::from_bytes(&self.0).sign(bytes).to_bytes())
        }
        fn machine_name(&self) -> String {
            format!("Mac {}", self.0[0])
        }
        fn dh(&self, their: &[u8; 32]) -> Option<[u8; 32]> {
            keys::node_dh(&self.0, their)
        }
    }

    fn node_of(seed: u8) -> [u8; 32] {
        SigningKey::from_bytes(&[seed; 32]).verifying_key().to_bytes()
    }

    fn user(sub: &str) -> auth::User {
        auth::User { sub: sub.into(), email: format!("{sub}@example.com"), name: sub.into(), picture: String::new() }
    }

    fn token(core: &Core, seed: u8, sub: &str, iat: u64) -> String {
        token_claims(
            core,
            serde_json::json!({
                "iss": "https://accounts.google.com", "aud": "app", "iat": iat, "exp": iat + 7200,
                "nonce": access::identity_nonce(&hex(&node_of(seed))), "email": format!("{sub}@example.com"),
                "email_verified": true, "name": sub, "sub": sub
            }),
        )
    }

    /// Devices of one account (or not), one keeper stub that keeps the register and relays, and a fake key store.
    struct Lab {
        cores: Vec<Core>,
        seeds: Vec<u8>,
        keyring: Vec<BTreeMap<String, ([u8; 32], u32)>>,
        clock: Rc<Cell<u64>>,
        reg: Option<(u32, [u8; 8])>,
        /// A register another device stores just before the next write.
        race: Option<(u32, [u8; 8])>,
        reachable: bool,
        silent_devices: bool,
        /// The keeper does not know any device.
        forgotten: bool,
        asks: Vec<([u8; 16], usize, Vec<u8>)>,
        verified: Vec<bool>,
        sent: Vec<Vec<ToKeeper>>,
    }

    impl Lab {
        fn new(n: usize) -> Lab {
            let clock = Rc::new(Cell::new(NOW));
            let seeds: Vec<u8> = (0..n as u8).map(|i| 40 + i).collect();
            let cores: Vec<Core> = seeds
                .iter()
                .map(|s| {
                    let mut core = Core::new(Box::new(Memory::default()), *s as u64);
                    core.set_device(Box::new(TestDevice([*s; 32], clock.clone())));
                    core.access.client_id = "app".into();
                    core.akey.test_keeper = Some("keeper@https://relay.test".into());
                    core
                })
                .collect();
            Lab {
                cores,
                seeds,
                keyring: vec![BTreeMap::new(); n],
                clock,
                reg: None,
                race: None,
                reachable: true,
                silent_devices: false,
                forgotten: false,
                asks: Vec::new(),
                verified: vec![false; n],
                sent: (0..n).map(|_| Vec::new()).collect(),
            }
        }

        fn sign_in(&mut self, i: usize, sub: &str) {
            // Certs of the test Google key in every store.
            let t = token(&self.cores[i], self.seeds[i], sub, NOW / 1000);
            let certs = self.cores[i].store.read("sync/google-certs.json").unwrap();
            for c in &self.cores {
                c.store.write("sync/google-certs.json", &certs).unwrap();
            }
            drop(t);
            let fx = self.cores[i].dispatch(
                Event::Auth(auth::In::Status { user: Some(user(sub)), client_id: "app".into() }),
                &Default::default(),
            );
            self.run(i, fx);
        }

        fn event(&mut self, i: usize, e: Event) {
            let fx = self.cores[i].dispatch(e, &Default::default());
            self.run(i, fx);
        }

        fn frame_to(&mut self, i: usize, msg: &FromKeeper) {
            let bytes = wire::encode(msg).unwrap();
            self.event(i, Event::Net(net::In::KeeperAccountFrame { bytes }));
        }

        fn sub(&self, i: usize) -> String {
            self.cores[i].auth.user.as_ref().map(|u| u.sub.clone()).unwrap_or_default()
        }

        fn advance_time(&mut self, ms: u64) {
            self.clock.set(self.clock.get() + ms);
        }

        fn tick(&mut self, i: usize) {
            self.event(i, Event::Tick);
        }

        /// Do what the shell and the keeper would do with the effects of core `i`.
        fn run(&mut self, i: usize, fx: Vec<Effect>) {
            let mut queue: Vec<(usize, Effect)> = fx.into_iter().map(|e| (i, e)).collect();
            while !queue.is_empty() {
                let (i, e) = queue.remove(0);
                let mut next: Vec<(usize, Effect)> = Vec::new();
                match e {
                    Effect::Auth(auth::Out::AccountKey { op }) => {
                        let sub = self.sub(i);
                        let reply = match op {
                            KeyOp::Load => self.keyring[i].get(&sub).copied(),
                            KeyOp::Create => {
                                let key = [(0xA0u8 + i as u8).wrapping_add(sub.bytes().last().unwrap()); 32];
                                Some(*self.keyring[i].entry(sub.clone()).or_insert((key, 1)))
                            }
                            KeyOp::Store { key, key_gen } => {
                                self.keyring[i].insert(sub.clone(), (key, key_gen));
                                Some((key, key_gen))
                            }
                        };
                        let (key, key_gen) = reply.map(|(k, g)| (Some(k), g)).unwrap_or((None, 0));
                        let fx = self.cores[i].dispatch(
                            Event::Auth(auth::In::AccountKey { sub, key, key_gen, problem: None }),
                            &Default::default(),
                        );
                        next.extend(fx.into_iter().map(|e| (i, e)));
                    }
                    Effect::Auth(auth::Out::Token { nonce } | auth::Out::TokenQuiet { nonce }) => {
                        let sub = self.sub(i);
                        let t = token(&self.cores[i], self.seeds[i], &sub, self.clock.get() / 1000);
                        let fx = self.cores[i].dispatch(
                            Event::Auth(auth::In::Token { nonce, token: t }),
                            &Default::default(),
                        );
                        next.extend(fx.into_iter().map(|e| (i, e)));
                    }
                    Effect::Net(net::Out::KeepAccount { addr: Some(_) }) if self.reachable => {
                        self.verified[i] = false;
                        let fx = self.cores[i].dispatch(Event::Net(net::In::KeeperAccountUp), &Default::default());
                        next.extend(fx.into_iter().map(|e| (i, e)));
                    }
                    Effect::Net(net::Out::KeepAccountSend { frame }) if self.reachable => {
                        let msg: ToKeeper = wire::decode(&frame).unwrap();
                        self.sent[i].push(msg.clone());
                        for (to, reply) in self.keeper(i, msg) {
                            let bytes = wire::encode(&reply).unwrap();
                            let fx = self.cores[to].dispatch(
                                Event::Net(net::In::KeeperAccountFrame { bytes }),
                                &Default::default(),
                            );
                            next.extend(fx.into_iter().map(|e| (to, e)));
                        }
                    }
                    _ => {}
                }
                // Depth first keeps the order a real connection would have.
                for (n, item) in next.into_iter().enumerate() {
                    queue.insert(n, item);
                }
            }
        }

        fn keeper(&mut self, from: usize, msg: ToKeeper) -> Vec<(usize, FromKeeper)> {
            let node = |lab: &Lab, i: usize| node_of(lab.seeds[i]);
            match msg {
                ToKeeper::Account { token } => {
                    self.verified[from] = !token.is_empty();
                    vec![(from, FromKeeper::Account { ok: true, why: 0 })]
                }
                ToKeeper::AccountResume { sub } => {
                    let ok = !sub.is_empty() && !self.forgotten;
                    self.verified[from] = ok;
                    vec![(from, FromKeeper::Account { ok, why: 0 })]
                }
                ToKeeper::KeyReg { base, r#gen: key_gen, kid } => {
                    if key_gen == 0 {
                        let (g, k) = self.reg.unwrap_or((0, [0; 8]));
                        return vec![(from, FromKeeper::KeyReg { why: 0, r#gen: g, kid: k })];
                    }
                    if let Some(r) = self.race.take() {
                        self.reg = Some(r);
                    }
                    let current = self.reg.map_or(0, |r| r.0);
                    if current == base {
                        self.reg = Some((key_gen, kid));
                        vec![(from, FromKeeper::KeyReg { why: 0, r#gen: key_gen, kid })]
                    } else {
                        let (g, k) = self.reg.unwrap();
                        vec![(from, FromKeeper::KeyReg { why: wire::REASON_STALE_REV, r#gen: g, kid: k })]
                    }
                }
                ToKeeper::DeviceAsk { id, req } => {
                    if self.silent_devices {
                        return Vec::new();
                    }
                    self.asks.retain(|a| a.0 != id);
                    if req.is_empty() {
                        return Vec::new();
                    }
                    self.asks.push((id, from, req.clone()));
                    let mut out = vec![(from, FromKeeper::DeviceAck { id, why: 0, left_ms: DEVICE_ASK_TTL_MS })];
                    for to in 0..self.cores.len() {
                        if to != from && self.verified[to] && self.sub(to) == self.sub(from) {
                            let n = node(self, from);
                            out.push((to, FromKeeper::DeviceAsk { id, node: n, req: req.clone(), left_ms: DEVICE_ASK_TTL_MS }));
                        }
                    }
                    out
                }
                ToKeeper::DeviceAnswer { id, ans } => {
                    if self.silent_devices {
                        return Vec::new();
                    }
                    let Some(pos) = self.asks.iter().position(|a| a.0 == id) else { return Vec::new() };
                    let (_, asker, _) = self.asks.remove(pos);
                    let n = node(self, from);
                    vec![
                        (from, FromKeeper::DeviceAck { id, why: 0, left_ms: 0 }),
                        (asker, FromKeeper::DeviceAnswer { id, from: n, ans }),
                    ]
                }
                _ => Vec::new(),
            }
        }

        /// A request frame as a keeper would pass it on to core `to`.
        fn deliver_request(&mut self, to: usize, id: [u8; 16], node: [u8; 32], req: Vec<u8>) {
            self.frame_to(to, &FromKeeper::DeviceAsk { id, node, req, left_ms: DEVICE_ASK_TTL_MS });
        }

        fn ak(&self, i: usize) -> Option<([u8; 32], u32)> {
            self.cores[i].auth.account_key.as_ref().map(|k| (k.key, k.key_gen))
        }
    }

    /// Core 0 is the first device, ready with a registered key.
    fn first_device() -> Lab {
        let mut lab = Lab::new(3);
        lab.sign_in(0, "sub-a");
        assert_eq!(state(&lab.cores[0]), KeyState::Ready);
        lab
    }

    // ----- codec -----

    #[test]
    fn recovery_code_round_trip_and_known_answer() {
        let key = [7u8; 32];
        let code = encode_code(&key, 1);
        assert_eq!(code.len(), 64);
        assert_eq!(code, KNOWN_CODE);
        assert_eq!(decode_code(&code), Ok((key, 1)));
        let typed = format!("{} {}", code[..32].to_lowercase().replace('0', "o").replace('1', "l"), &code[32..]);
        let dashed: String = typed.as_bytes().chunks(4).map(|c| std::str::from_utf8(c).unwrap()).collect::<Vec<_>>().join("-");
        assert_eq!(decode_code(&dashed), Ok((key, 1)));
        assert_eq!(decode_code(&code[..63]), Err(CodeError::Typo));
        assert_eq!(decode_code("U".repeat(64).as_str()), Err(CodeError::Typo));
    }

    const KNOWN_CODE: &str = "040000010W3GE1R70W3GE1R70W3GE1R70W3GE1R70W3GE1R70W3GE1R70W3JYW3Z";

    #[test]
    fn every_single_character_change_is_caught_or_gives_another_key_id() {
        let key = [0x5Au8; 32];
        let code = encode_code(&key, 1);
        let original = key_id(&key, 1);
        let mut caught = 0;
        for pos in 0..code.len() {
            for c in ALPHABET.iter().map(|c| *c as char).filter(|c| *c != code.as_bytes()[pos] as char) {
                let mut changed = code.clone();
                changed.replace_range(pos..pos + 1, &c.to_string());
                match decode_code(&changed) {
                    Err(CodeError::Typo) => caught += 1,
                    Ok((k, g)) => assert_ne!(key_id(&k, g), original, "{pos} {c}"),
                    Err(e) => panic!("{e:?}"),
                }
            }
        }
        assert!(caught > 1900, "{caught}");
    }

    #[test]
    fn key_id_and_device_code_known_answers() {
        assert_eq!(hex(&key_id(&[7; 32], 1)), KNOWN_KID);
        assert_ne!(key_id(&[7; 32], 1), key_id(&[7; 32], 2));
        assert_eq!(device_code(&node_of(9), "sub-a"), KNOWN_DEVICE_CODE);
        assert_ne!(device_code(&node_of(9), "sub-a"), device_code(&node_of(9), "sub-b"));
        assert_ne!(device_code(&node_of(9), "sub-a"), device_code(&node_of(10), "sub-a"));
    }

    const KNOWN_KID: &str = "17a0c241fc3a8683";
    const KNOWN_DEVICE_CODE: &str = "6995 1798";

    // ----- state machine -----

    #[test]
    fn the_first_device_makes_and_registers_a_key_and_has_an_unsaved_code() {
        let lab = first_device();
        let (key, key_gen) = lab.ak(0).unwrap();
        assert_eq!(lab.reg, Some((key_gen, key_id(&key, key_gen))));
        assert_eq!(lab.cores[0].akey.view.registered, Some(key_id(&key, key_gen)));
        assert!(!code_saved(&lab.cores[0]));
        assert_eq!(recovery_code(&lab.cores[0]), Some(encode_code(&key, key_gen)));
        let file = String::from_utf8(lab.cores[0].store.read(KEY_FILE).unwrap()).unwrap();
        assert!(file.contains("sub-a") && file.contains("\"codeSaved\":false"), "{file}");
        assert!(!file.contains(&hex(&key)) && !file.contains(&encode_code(&key, key_gen)), "no secret in the file");
    }

    #[test]
    fn marking_the_code_saved_is_remembered_without_the_key() {
        let mut lab = first_device();
        let fx = mark_code_saved(&mut lab.cores[0]);
        assert!(fx.contains(&Effect::View) && code_saved(&lab.cores[0]));
        let file = String::from_utf8(lab.cores[0].store.read(KEY_FILE).unwrap()).unwrap();
        assert!(file.contains("\"codeSaved\":true"));
    }

    #[test]
    fn a_second_fresh_device_at_the_same_moment_loses_the_register_and_asks() {
        let mut lab = Lab::new(2);
        let other = (1, key_id(&[0xEE; 32], 1));
        lab.race = Some(other);
        lab.sign_in(1, "sub-a");
        assert_eq!(lab.reg, Some(other));
        assert!(matches!(state(&lab.cores[1]), KeyState::Asking { .. }), "{:?}", state(&lab.cores[1]));
        assert_eq!(lab.ak(1), None, "the new key is not used");
    }

    #[test]
    fn a_new_device_asks_the_first_approves_and_the_second_reads_what_the_first_sealed() {
        let mut lab = first_device();
        lab.sign_in(1, "sub-a");
        let KeyState::Asking { code, .. } = state(&lab.cores[1]) else { panic!("{:?}", state(&lab.cores[1])) };
        assert_eq!(code, device_code(&node_of(lab.seeds[1]), "sub-a"));
        let reqs = requests(&lab.cores[0]);
        assert_eq!(reqs.len(), 1, "{:?}", state(&lab.cores[0]));
        assert_eq!((reqs[0].code.as_str(), reqs[0].clash, reqs[0].name.as_str()), (code.as_str(), false, "Mac 41"));
        let fx = approve(&mut lab.cores[0], reqs[0].id);
        lab.run(0, fx);
        assert_eq!(state(&lab.cores[1]), KeyState::Ready);
        assert_eq!(lab.ak(1), lab.ak(0));
        assert!(requests(&lab.cores[0]).is_empty());
        let (key, _) = lab.ak(0).unwrap();
        let card = ref_keep::account::Card {
            v: 1, board: "b".into(), title: "T".into(), founder: [1; 32],
            keeper: ref_keep::record::KeeperAddr { node: [2; 32], relay: "https://r".into() },
            access: vec!["{}".into()], updated_ms: 1, color: None, swatches: vec![],
        };
        let sealed = ref_keep::account::seal_card(&key, &[3; 16], &card);
        let (key2, _) = lab.ak(1).unwrap();
        assert_eq!(ref_keep::account::open_card(&key2, &[3; 16], &sealed).map_err(|e| e.to_string()), Ok(card));
        // The second device keeps what it got and does not ask again.
        assert_eq!(lab.keyring[1].get("sub-a").map(|k| k.0), Some(key));
        assert!(code_saved(&lab.cores[1]));
    }

    #[test]
    fn not_my_device_ends_the_wait_with_refused() {
        let mut lab = first_device();
        lab.sign_in(1, "sub-a");
        let id = requests(&lab.cores[0])[0].id;
        let fx = refuse(&mut lab.cores[0], id);
        lab.run(0, fx);
        assert_eq!(state(&lab.cores[1]), KeyState::Problem(KeyProblem::Refused));
        assert_eq!(lab.ak(1), None);
    }

    #[test]
    fn an_unanswered_request_expires_and_ask_again_makes_a_new_one() {
        let mut lab = first_device();
        lab.sign_in(1, "sub-a");
        let first = lab.cores[1].akey.ask.as_ref().unwrap().id;
        lab.advance_time(DEVICE_ASK_TTL_MS + 1);
        lab.tick(1);
        assert_eq!(state(&lab.cores[1]), KeyState::Problem(KeyProblem::Expired));
        let fx = request_key(&mut lab.cores[1]);
        lab.run(1, fx);
        assert!(matches!(state(&lab.cores[1]), KeyState::Asking { .. }));
        assert_ne!(lab.cores[1].akey.ask.as_ref().unwrap().id, first);
    }

    #[test]
    fn time_left_updates_at_most_once_a_second_and_only_while_asking() {
        let mut lab = first_device();
        lab.tick(1);
        assert!(lab.cores[1].akey.last_tick == 0, "nothing to count down");
        lab.sign_in(1, "sub-a");
        lab.tick(1);
        let left = |lab: &Lab| match state(&lab.cores[1]) {
            KeyState::Asking { left_ms, .. } => left_ms,
            other => panic!("{other:?}"),
        };
        let l0 = left(&lab);
        lab.advance_time(400);
        lab.tick(1);
        assert_eq!(left(&lab), l0, "less than a second");
        lab.advance_time(700);
        lab.tick(1);
        assert_eq!(left(&lab), l0 - 1100);
    }

    #[test]
    fn a_recovery_code_makes_the_device_ready_while_the_keeper_says_nothing_on_devices() {
        let mut lab = first_device();
        lab.silent_devices = true;
        let code = recovery_code(&lab.cores[0]).unwrap();
        lab.sign_in(1, "sub-a");
        let fx = enter_code(&mut lab.cores[1], &format!("{} {}", &code[..32], &code[32..].to_lowercase())).unwrap();
        lab.run(1, fx);
        assert_eq!(state(&lab.cores[1]), KeyState::Ready);
        assert_eq!(lab.ak(1), lab.ak(0));
    }

    #[test]
    fn a_code_of_another_key_or_with_a_typo_is_refused_before_anything_is_stored() {
        let mut lab = first_device();
        lab.sign_in(1, "sub-a");
        let stranger = encode_code(&[0x33; 32], 1);
        assert_eq!(enter_code(&mut lab.cores[1], &stranger).err(), Some(CodeError::OtherKey));
        let mut typo = recovery_code(&lab.cores[0]).unwrap();
        typo.replace_range(5..6, if &typo[5..6] == "2" { "3" } else { "2" });
        assert_eq!(enter_code(&mut lab.cores[1], &typo).err(), Some(CodeError::Typo));
        assert_eq!(lab.ak(1), None);
        assert!(lab.keyring[1].is_empty());
    }

    #[test]
    fn a_tab_that_does_not_lead_checks_the_code_itself_before_forwarding() {
        let mut lab = first_device();
        lab.sign_in(1, "sub-a");
        let mut tab = Core::new(Box::new(Memory::default()), 1);
        tab.dispatch(Event::Account(hub::In::Role { lead: false, others: false, open: vec![] }), &Default::default());
        tab.akey.view = lab.cores[1].akey.view.clone();
        let forwarded = |fx: &[Effect]| fx.iter().any(|e| matches!(e, Effect::Account(hub::Out::Cmd(_))));
        let stranger = encode_code(&[0x33; 32], 1);
        assert_eq!(enter_code(&mut tab, &stranger).err(), Some(CodeError::OtherKey));
        assert_eq!(enter_code(&mut tab, "AAAA").err(), Some(CodeError::Typo));
        let good = recovery_code(&lab.cores[0]).unwrap();
        assert!(forwarded(&enter_code(&mut tab, &good).unwrap()));
    }

    #[test]
    fn a_keyring_key_that_is_not_the_registered_one_asks_and_is_not_used() {
        let mut lab = Lab::new(2);
        lab.reg = Some((1, key_id(&[0xEE; 32], 1)));
        lab.keyring[1].insert("sub-a".into(), ([0x11; 32], 1));
        lab.sign_in(1, "sub-a");
        assert!(matches!(state(&lab.cores[1]), KeyState::Asking { .. }));
        assert_eq!(lab.ak(1), None);
    }

    #[test]
    fn an_empty_register_and_a_keyring_key_registers_it() {
        let mut lab = Lab::new(1);
        lab.keyring[0].insert("sub-a".into(), ([0x11; 32], 1));
        lab.sign_in(0, "sub-a");
        assert_eq!(state(&lab.cores[0]), KeyState::Ready);
        assert_eq!(lab.reg, Some((1, key_id(&[0x11; 32], 1))));
        assert!(!code_saved(&lab.cores[0]), "the app may have closed before the code was shown");
    }

    #[test]
    fn a_late_answer_of_the_key_store_never_replaces_or_fails_the_key_being_made() {
        let mut lab = Lab::new(1);
        lab.reachable = false;
        lab.sign_in(0, "sub-a");
        lab.cores[0].akey.up = true;
        lab.cores[0].akey.reg = Reg::Known(None);
        let fx = advance(&mut lab.cores[0]);
        assert!(fx.contains(&Effect::Auth(auth::Out::AccountKey { op: KeyOp::Create })));
        assert!(on_key(&mut lab.cores[0], "sub-a", None, 0, None).is_empty(), "an old Load that found nothing");
        assert!(lab.cores[0].akey.creating && lab.cores[0].akey.problem.is_none());
        on_key(&mut lab.cores[0], "sub-a", Some([5; 32]), 1, None);
        assert_eq!(lab.cores[0].akey.stored, Some(([5; 32], 1)));
        // "Ask again" while a Create is under way: its answer counts as the stored key.
        lab.cores[0].akey.creating = true;
        request_key(&mut lab.cores[0]);
        on_key(&mut lab.cores[0], "sub-a", Some([5; 32]), 1, None);
        assert_eq!(lab.cores[0].akey.stored, Some(([5; 32], 1)));
    }

    #[test]
    fn a_failed_google_sign_in_waits_for_a_click_and_then_works() {
        let mut lab = first_device();
        lab.cores[1].akey.test_keeper = Some("keeper@https://relay.test".into());
        // The request needs a token; the browser page is closed instead.
        let fx = lab.cores[1].dispatch(
            Event::Auth(auth::In::Status { user: Some(user("sub-a")), client_id: "app".into() }),
            &Default::default(),
        );
        assert!(fx.contains(&Effect::Auth(auth::Out::AccountKey { op: KeyOp::Load })));
        on_key(&mut lab.cores[1], "sub-a", None, 0, None);
        let fx = on_up(&mut lab.cores[1]);
        assert!(fx.iter().any(|e| matches!(e, Effect::Auth(auth::Out::TokenQuiet { .. }))), "no browser by itself");
        lab.event(1, Event::Auth(auth::In::NoToken));
        assert_eq!(state(&lab.cores[1]), KeyState::Problem(KeyProblem::SignIn));
        assert!(needs_sign_in(&lab.cores[1]));
        assert!(!tick(&mut lab.cores[1]).iter().any(|e| matches!(e, Effect::Auth(_))), "never by itself");
        // "Ask again" may open the browser; a fresh sign-in of the same account goes on by itself.
        let again = request_key(&mut lab.cores[1]);
        assert!(again.contains(&Effect::Auth(auth::Out::AccountKey { op: KeyOp::Load })));
        on_key(&mut lab.cores[1], "sub-a", None, 0, None);
        assert!(on_up(&mut lab.cores[1]).iter().any(|e| matches!(e, Effect::Auth(auth::Out::Token { .. }))));
        lab.event(1, Event::Auth(auth::In::Failed("closed".into())));
        assert!(needs_sign_in(&lab.cores[1]));
        let user = lab.cores[1].auth.user.clone();
        lab.event(1, Event::Auth(auth::In::Status { user, client_id: "app".into() }));
        assert!(matches!(state(&lab.cores[1]), KeyState::Asking { .. }) && !needs_sign_in(&lab.cores[1]));
        // On the approving side the request stays listed and Add works on the second try.
        let id = requests(&lab.cores[0])[0].id;
        assert!(!approve(&mut lab.cores[0], id).is_empty());
        lab.event(0, Event::Auth(auth::In::Failed("closed".into())));
        assert_eq!(state(&lab.cores[0]), KeyState::Ready);
        let fx = approve(&mut lab.cores[0], id);
        lab.run(0, fx);
        assert_eq!(lab.ak(1), lab.ak(0));
    }

    #[test]
    fn the_next_start_signs_in_without_a_token_and_a_forgotten_device_shows_one() {
        let mut lab = first_device();
        let resumes = |lab: &Lab| lab.sent[0].iter().filter(|m| matches!(m, ToKeeper::AccountResume { sub } if sub == "sub-a")).count();
        let tokens = |lab: &Lab| lab.sent[0].iter().filter(|m| matches!(m, ToKeeper::Account { .. })).count();
        assert_eq!((resumes(&lab), tokens(&lab)), (0, 1));
        lab.cores[0].access.token = None;
        lab.event(0, Event::Net(net::In::KeeperAccountUp));
        assert_eq!((resumes(&lab), tokens(&lab)), (1, 1));
        assert!(account_ok(&lab.cores[0]));
        lab.forgotten = true;
        lab.event(0, Event::Net(net::In::KeeperAccountUp));
        assert_eq!((resumes(&lab), tokens(&lab)), (2, 2));
        assert!(account_ok(&lab.cores[0]));
        // Signing out tells the keeper, and the next account does not resume as this one.
        lab.event(0, Event::Auth(auth::In::Status { user: None, client_id: "app".into() }));
        assert!(matches!(lab.sent[0].last(), Some(ToKeeper::AccountResume { sub }) if sub.is_empty()));
        assert!(!remembered(&lab.cores[0]));
    }

    #[test]
    fn a_code_is_not_taken_before_the_accounts_key_is_known() {
        let mut lab = first_device();
        let code = recovery_code(&lab.cores[0]).unwrap();
        lab.reachable = false;
        lab.sign_in(1, "sub-a");
        assert_eq!(enter_code(&mut lab.cores[1], &code).err(), Some(CodeError::NotConnected));
        assert!(lab.keyring[1].is_empty());
    }

    #[test]
    fn signing_in_with_only_a_token_starts_the_key_too() {
        let mut lab = Lab::new(1);
        let t = token(&lab.cores[0], lab.seeds[0], "sub-a", NOW / 1000);
        let nonce = access::identity_nonce(&hex(&node_of(lab.seeds[0])));
        let fx = lab.cores[0].dispatch(Event::Auth(auth::In::Token { nonce, token: t }), &Default::default());
        lab.run(0, fx);
        assert_eq!(state(&lab.cores[0]), KeyState::Ready);
    }

    #[test]
    fn a_request_and_an_answer_wait_for_new_google_keys() {
        let mut lab = first_device();
        lab.sign_in(1, "sub-a");
        let certs = lab.cores[0].store.read("sync/google-certs.json").unwrap();
        let none = br#"{"keys":[]}"#;
        let id = requests(&lab.cores[0])[0].id;
        lab.cores[1].store.write("sync/google-certs.json", none).unwrap();
        let fx = approve(&mut lab.cores[0], id);
        lab.run(0, fx);
        assert_eq!(lab.ak(1), None);
        lab.event(1, Event::Auth(auth::In::Certs(certs.clone())));
        assert_eq!(lab.ak(1), lab.ak(0), "the answer came once and was kept");

        lab.cores[0].store.write("sync/google-certs.json", none).unwrap();
        lab.sign_in(2, "sub-a");
        lab.cores[0].store.write("sync/google-certs.json", none).unwrap();
        lab.cores[0].akey.held.clear();
        let (id, from, req) = lab.asks.last().cloned().unwrap();
        let node = node_of(lab.seeds[from]);
        lab.deliver_request(0, id, node, req);
        assert!(requests(&lab.cores[0]).is_empty());
        lab.event(0, Event::Auth(auth::In::Certs(certs)));
        assert_eq!(requests(&lab.cores[0]).len(), 1);
    }

    #[test]
    fn a_keeper_that_is_busy_leaves_a_ready_device_ready_and_is_asked_again() {
        let mut lab = first_device();
        on_up(&mut lab.cores[0]);
        on_account_frame(&mut lab.cores[0], true, 0);
        let busy = |core: &mut Core| on_key_reg(core, wire::REASON_RATE_LIMITED, 0, [0; 8]);
        busy(&mut lab.cores[0]);
        assert_eq!(state(&lab.cores[0]), KeyState::Ready);
        assert!(tick(&mut lab.cores[0]).is_empty());
        lab.advance_time(RETRY_MS);
        lab.tick(0);
        assert!(matches!(lab.cores[0].akey.reg, Reg::Known(Some(_))));
        // Too many requests is no answer about the account: the next start still needs no token.
        on_account_frame(&mut lab.cores[0], false, wire::REASON_RATE_LIMITED);
        assert!(remembered(&lab.cores[0]));
        on_account_frame(&mut lab.cores[0], false, wire::REASON_SIGN_IN_NEEDED);
        assert!(!remembered(&lab.cores[0]));
    }

    #[test]
    fn an_unreachable_keeper_leaves_a_device_with_a_key_ready_and_one_without_waiting() {
        let mut lab = Lab::new(2);
        lab.reachable = false;
        lab.keyring[0].insert("sub-a".into(), ([0x11; 32], 1));
        lab.sign_in(0, "sub-a");
        lab.sign_in(1, "sub-a");
        assert_eq!(state(&lab.cores[0]), KeyState::Ready);
        assert_eq!(lab.ak(0), Some(([0x11; 32], 1)));
        assert_eq!(state(&lab.cores[1]), KeyState::Problem(KeyProblem::Offline));
        // The keeper is back and names another key: the device stops using its own.
        lab.reachable = true;
        lab.reg = Some((1, key_id(&[0xEE; 32], 1)));
        let fx = request_key(&mut lab.cores[0]);
        lab.run(0, fx);
        assert_eq!(lab.ak(0), None);
        assert!(matches!(state(&lab.cores[0]), KeyState::Asking { .. }));
    }

    #[test]
    fn sign_out_keeps_the_stored_key_and_clears_the_core_and_sign_in_is_ready_without_asking() {
        let mut lab = first_device();
        let key = lab.ak(0).unwrap();
        let fx = lab.cores[0].dispatch(
            Event::Auth(auth::In::Status { user: None, client_id: "app".into() }),
            &Default::default(),
        );
        assert!(fx.contains(&Effect::Net(net::Out::KeepAccount { addr: None })));
        lab.run(0, fx);
        assert_eq!((state(&lab.cores[0]), lab.ak(0)), (KeyState::Off, None));
        assert_eq!(lab.keyring[0].get("sub-a"), Some(&key));
        let before = lab.sent[0].len();
        lab.sign_in(0, "sub-a");
        assert_eq!(state(&lab.cores[0]), KeyState::Ready);
        assert!(!lab.sent[0][before..].iter().any(|m| matches!(m, ToKeeper::DeviceAsk { .. })));
    }

    #[test]
    fn another_account_never_reads_the_first_ones_key() {
        let mut lab = first_device();
        let first = lab.ak(0).unwrap();
        // The stub keeps one register: the other account has none.
        lab.reg = None;
        lab.sign_in(0, "sub-b");
        let second = lab.ak(0).unwrap();
        assert_ne!(second.0, first.0);
        assert_eq!(lab.keyring[0].len(), 2, "one entry per account");
        assert_eq!(lab.keyring[0].get("sub-a"), Some(&first));
    }

    // ----- checks on requests -----

    struct ReqKnobs {
        token_sub: &'static str,
        token_seed: u8,
        iat: u64,
        bad_sig: bool,
        keeper_seed: u8,
        id: [u8; 16],
    }

    fn knobs(lab: &Lab) -> ReqKnobs {
        ReqKnobs { token_sub: "sub-a", token_seed: 60, iat: lab.clock.get() / 1000, bad_sig: false, keeper_seed: 60, id: [9; 16] }
    }

    /// A request of the device with seed 60, built by hand so each field can be wrong.
    fn deliver(lab: &mut Lab, k: ReqKnobs) {
        let name = "Evil Mac";
        let tok = token(&lab.cores[0], k.token_seed, k.token_sub, k.iat);
        let mut signed = ASK_SIGN.to_vec();
        signed.extend_from_slice(&k.id);
        signed.extend_from_slice(blake3::hash(name.as_bytes()).as_bytes());
        signed.extend_from_slice(blake3::hash(tok.as_bytes()).as_bytes());
        if k.bad_sig {
            signed.push(1);
        }
        let sig = hex(&SigningKey::from_bytes(&[60; 32]).sign(&signed).to_bytes());
        let req = Req { v: 1, id: hex(&k.id), node: hex(&node_of(60)), name: name.into(), token: tok, sig };
        lab.deliver_request(0, k.id, node_of(k.keeper_seed), serde_json::to_vec(&req).unwrap());
    }

    #[test]
    fn a_good_hand_made_request_is_listed() {
        let mut lab = first_device();
        let k = knobs(&lab);
        deliver(&mut lab, k);
        assert_eq!(requests(&lab.cores[0]).len(), 1);
    }

    #[test]
    fn a_request_that_fails_a_check_is_never_listed() {
        let cases: Vec<(&str, Box<dyn Fn(&mut ReqKnobs)>)> = vec![
            ("token of another sub", Box::new(|k| k.token_sub = "sub-b")),
            ("token bound to another device key", Box::new(|k| k.token_seed = 61)),
            ("token older than an hour", Box::new(|k| k.iat -= 3601)),
            ("bad signature", Box::new(|k| k.bad_sig = true)),
            ("keeper node differs from the one inside", Box::new(|k| k.keeper_seed = 62)),
        ];
        for (name, change) in cases {
            let mut lab = first_device();
            let mut k = knobs(&lab);
            change(&mut k);
            deliver(&mut lab, k);
            assert!(requests(&lab.cores[0]).is_empty(), "{name}");
        }
    }

    #[test]
    fn two_requests_with_one_device_code_clash_and_cannot_be_approved() {
        let mut lab = first_device();
        let mut a = knobs(&lab);
        a.id = [1; 16];
        deliver(&mut lab, a);
        let mut b = knobs(&lab);
        b.id = [2; 16];
        deliver(&mut lab, b);
        let reqs = requests(&lab.cores[0]);
        assert_eq!(reqs.len(), 2);
        assert!(reqs.iter().all(|r| r.clash));
        let before = lab.sent[0].len();
        let fx = approve(&mut lab.cores[0], [1; 16]);
        assert!(fx.is_empty(), "no token is even asked for");
        lab.run(0, fx);
        assert!(lab.sent[0].len() == before);
        assert_eq!(requests(&lab.cores[0]).len(), 2);
    }

    #[test]
    fn a_device_that_is_not_ready_holds_requests_until_it_is_and_answers_nothing_before() {
        let mut lab = Lab::new(2);
        lab.reachable = false;
        lab.sign_in(0, "sub-a");
        let k = knobs(&lab);
        deliver(&mut lab, k);
        assert!(requests(&lab.cores[0]).is_empty());
    }

    // ----- checks on answers -----

    struct AnsKnobs {
        id: [u8; 16],
        from_seed: u8,
        token_sub: &'static str,
        bad_sig: bool,
        seal_for: u8,
        key: [u8; 32],
        key_gen: u32,
    }

    /// B (core 1) is asking; deliver an answer made by hand.
    fn answer_with(lab: &mut Lab, f: impl FnOnce(&mut AnsKnobs)) {
        let (key, key_gen) = lab.ak(0).unwrap();
        let ask_id = lab.cores[1].akey.ask.as_ref().unwrap().id;
        let mut k = AnsKnobs { id: ask_id, from_seed: 50, token_sub: "sub-a", bad_sig: false, seal_for: lab.seeds[1], key, key_gen };
        f(&mut k);
        let wrap = keys::seal(&node_of(k.seal_for), &k.id, k.key_gen, &k.key).unwrap().to_vec();
        let mut signed = ANSWER_SIGN.to_vec();
        signed.extend_from_slice(&k.id);
        signed.extend_from_slice(&node_of(lab.seeds[1]));
        signed.extend_from_slice(&k.key_gen.to_be_bytes());
        signed.extend_from_slice(&wrap);
        if k.bad_sig {
            signed.push(1);
        }
        let tok = token(&lab.cores[0], k.from_seed, k.token_sub, lab.clock.get() / 1000);
        let ans = Ans {
            v: 1, id: hex(&k.id), node: hex(&node_of(k.from_seed)), token: tok, key_gen: k.key_gen,
            wrap: hex(&wrap), sig: hex(&SigningKey::from_bytes(&[k.from_seed; 32]).sign(&signed).to_bytes()),
        };
        let ans = serde_json::to_vec(&ans).unwrap();
        lab.frame_to(1, &FromKeeper::DeviceAnswer { id: k.id, from: node_of(k.from_seed), ans });
    }

    fn asking_lab() -> Lab {
        let mut lab = first_device();
        lab.sign_in(1, "sub-a");
        assert!(matches!(state(&lab.cores[1]), KeyState::Asking { .. }));
        lab
    }

    #[test]
    fn a_good_hand_made_answer_is_taken() {
        let mut lab = asking_lab();
        answer_with(&mut lab, |_| {});
        assert_eq!(state(&lab.cores[1]), KeyState::Ready);
    }

    #[test]
    fn an_answer_that_fails_a_check_stores_nothing_and_the_device_keeps_asking() {
        let cases: Vec<(&str, Box<dyn Fn(&mut AnsKnobs)>)> = vec![
            ("wrong id", Box::new(|k| k.id = [7; 16])),
            ("device of another sub", Box::new(|k| k.token_sub = "sub-b")),
            ("bad signature", Box::new(|k| k.bad_sig = true)),
            ("sealed for another device", Box::new(|k| k.seal_for = 99)),
            ("a key that is not the registered one", Box::new(|k| k.key = [0x77; 32])),
        ];
        for (name, change) in cases {
            let mut lab = asking_lab();
            answer_with(&mut lab, change);
            assert!(matches!(state(&lab.cores[1]), KeyState::Asking { .. }), "{name}: {:?}", state(&lab.cores[1]));
            assert_eq!(lab.ak(1), None, "{name}");
            assert!(lab.keyring[1].is_empty(), "{name}");
        }
    }

    #[test]
    fn an_answer_from_another_device_than_the_keepers_from_is_ignored() {
        let mut lab = asking_lab();
        let ask_id = lab.cores[1].akey.ask.as_ref().unwrap().id;
        let (key, key_gen) = lab.ak(0).unwrap();
        let wrap = keys::seal(&node_of(lab.seeds[1]), &ask_id, key_gen, &key).unwrap().to_vec();
        let mut signed = ANSWER_SIGN.to_vec();
        signed.extend_from_slice(&ask_id);
        signed.extend_from_slice(&node_of(lab.seeds[1]));
        signed.extend_from_slice(&key_gen.to_be_bytes());
        signed.extend_from_slice(&wrap);
        let ans = Ans {
            v: 1, id: hex(&ask_id), node: hex(&node_of(50)), token: token(&lab.cores[0], 50, "sub-a", lab.clock.get() / 1000),
            key_gen, wrap: hex(&wrap), sig: hex(&SigningKey::from_bytes(&[50; 32]).sign(&signed).to_bytes()),
        };
        let ans = serde_json::to_vec(&ans).unwrap();
        lab.frame_to(1, &FromKeeper::DeviceAnswer { id: ask_id, from: node_of(77), ans });
        assert!(matches!(state(&lab.cores[1]), KeyState::Asking { .. }));
    }

    #[test]
    fn nothing_prints_the_key_or_a_code() {
        let lab = first_device();
        let (key, key_gen) = lab.ak(0).unwrap();
        let shown = format!("{:?} {:?} {:?}", lab.cores[0].akey.view, lab.cores[0].auth.account_key, KeyOp::Store { key, key_gen });
        assert!(!shown.contains(&format!("{key:?}")) && !shown.contains(&encode_code(&key, key_gen)), "{shown}");
        let cmd = format!("{:?}", Cmd::EnterCode(encode_code(&key, key_gen)));
        assert!(!cmd.contains(&encode_code(&key, key_gen)));
    }
}
