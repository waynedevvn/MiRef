//! Google sign-in for MiRef: system browser, PKCE loopback, refresh.
//!
//! Installed-app OAuth (PKCE S256, `http://127.0.0.1:<port>`). The egui shell
//! never awaits. [`Auth`] owns a tokio runtime and blocks on it.

mod callback;
mod id_token;
mod pkce;
mod refresh;
mod store;

#[cfg(debug_assertions)]
pub use store::use_account_key_file;
pub use store::{AccountKey, account_key_create, account_key_load, account_key_store};

use anyhow::{anyhow, bail, Context};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const USERINFO_URL: &str = "https://openidconnect.googleapis.com/v1/userinfo";
const SCOPES: &str = "openid email profile";

const REFRESH_BUDGET: Duration = Duration::from_secs(20);
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(300);
const CONN_READ_TIMEOUT: Duration = Duration::from_secs(5);

/// The signed-in Google account. `sub` is the OpenID subject.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoogleUser {
    pub sub: String,
    pub email: String,
    pub name: String,
    pub picture: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredSession {
    access: String,
    refresh: String,
    access_exp: i64,
    user: GoogleUser,
    /// Google's signed statement of who signed in, tied to `identity_nonce`.
    #[serde(default)]
    identity_token: Option<String>,
    #[serde(default)]
    identity_nonce: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TokenResp {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    expires_in: i64,
    #[serde(default)]
    id_token: Option<String>,
}

struct Inner {
    client_id: String,
    client_secret: String,
    store_dir: PathBuf,
    http: reqwest::Client,
    session: Mutex<Option<StoredSession>>,
    refresh_lock: tokio::sync::Mutex<()>,
}

/// Sync facade. Dropping it drops the runtime.
pub struct Auth {
    rt: tokio::runtime::Runtime,
    inner: Arc<Inner>,
}

impl Auth {
    /// `client_id` / `client_secret` are the Google desktop OAuth client.
    /// An empty argument falls back to `MIREF_GOOGLE_CLIENT_ID` /
    /// `MIREF_GOOGLE_CLIENT_SECRET`. Tokens go to the keyring, or to
    /// `{store_dir}/session.json` (mode 0600).
    pub fn new(client_id: &str, client_secret: &str, store_dir: &Path) -> Self {
        let client_id = configured(client_id, "MIREF_GOOGLE_CLIENT_ID");
        let client_secret = configured(client_secret, "MIREF_GOOGLE_CLIENT_SECRET");
        // Same reqwest as iroh (0.13, rustls-no-provider). Install iroh's ring
        // provider so we do not pull a second crypto stack (aws-lc-rs).
        let _ = rustls::crypto::ring::default_provider().install_default();
        let http = reqwest::Client::builder()
            .tls_backend_rustls()
            .user_agent("e18-ref")
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(30))
            .build()
            .expect("http client");
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("ref-auth runtime");
        let session = store::load(store_dir, &client_id);
        Self {
            rt,
            inner: Arc::new(Inner {
                client_id,
                client_secret,
                store_dir: store_dir.to_path_buf(),
                http,
                session: Mutex::new(session),
                refresh_lock: tokio::sync::Mutex::new(()),
            }),
        }
    }

    pub fn user(&self) -> Option<GoogleUser> {
        self.inner.session.lock().unwrap().as_ref().map(|s| s.user.clone())
    }

    pub fn is_signed_in(&self) -> bool {
        self.inner.session.lock().unwrap().is_some()
    }

    /// Opens the system browser at Google's authorization endpoint and waits for the loopback redirect.
    pub fn sign_in_blocking(&self) -> anyhow::Result<GoogleUser> {
        self.rt.block_on(self.inner.sign_in(None))
    }

    /// Sign in and keep an identity token bound to `nonce`.
    pub fn sign_in_bound_blocking(&self, nonce: &str) -> anyhow::Result<GoogleUser> {
        self.rt.block_on(self.inner.sign_in(Some(nonce)))
    }

    /// The identity token from the last sign-in, if it was bound to `nonce`.
    pub fn identity_token(&self, nonce: &str) -> Option<String> {
        let session = self.inner.session.lock().unwrap();
        let session = session.as_ref()?;
        // Google id_tokens live one hour; resending an expired one made Share fail with "sign-in has
        // expired" on every Retry. `None` sends the caller through a fresh bound sign-in instead.
        (session.identity_nonce.as_deref() == Some(nonce))
            .then(|| session.identity_token.clone())?
            .filter(|token| id_token::usable(token, now_unix(), 60))
    }

    /// Deletes the local session. Does not revoke the grant at Google.
    pub fn sign_out(&self) -> anyhow::Result<()> {
        self.inner.sign_out()
    }

    /// Refresh a token rejected by the server, reusing a concurrent refresh if possible.
    pub fn refresh_access_token(&self, rejected: &str) -> anyhow::Result<String> {
        self.rt.block_on(async {
            let _guard = self.inner.refresh_lock.lock().await;
            let current = self.inner.cached().ok_or_else(|| anyhow!("Sign in with Google first"))?;
            if current.access != rejected { return Ok(current.access); }
            self.inner.exchange_refresh(&current).await
        })
    }

    /// A usable access token, refreshing first when 60 seconds or less remain.
    pub fn access_token(&self) -> anyhow::Result<String> {
        self.rt.block_on(self.inner.access_token())
    }

    /// The account key (devsync) stored for the Google account `sub` on this device.
    pub fn account_key_load(&self, sub: &str) -> anyhow::Result<Option<AccountKey>> {
        store::account_key_load(&self.inner.store_dir, sub)
    }

    /// Make an account key for `sub` and store it before returning (32 OS random bytes, generation 1).
    pub fn account_key_create(&self, sub: &str) -> anyhow::Result<AccountKey> {
        store::account_key_create(&self.inner.store_dir, sub)
    }

    /// Store `key` as the account key of `sub`.
    pub fn account_key_store(&self, sub: &str, key: &AccountKey) -> anyhow::Result<()> {
        store::account_key_store(&self.inner.store_dir, sub, key)
    }
}

impl Inner {
    fn sign_out(&self) -> anyhow::Result<()> {
        *self.session.lock().unwrap() = None;
        // The account key is per Google account and stays: signing out does not delete it.
        store::delete(&self.store_dir, &self.client_id)
    }

    fn cached(&self) -> Option<StoredSession> {
        self.session.lock().unwrap().clone()
    }

    fn keep(&self, session: StoredSession) -> anyhow::Result<()> {
        store::save(&self.store_dir, &self.client_id, &session)?;
        *self.session.lock().unwrap() = Some(session);
        Ok(())
    }

    fn require_client(&self) -> anyhow::Result<()> {
        if self.client_id.is_empty() || self.client_secret.is_empty() {
            bail!(
                "Google client id and secret are required (Auth::new arguments, or MIREF_GOOGLE_CLIENT_ID and MIREF_GOOGLE_CLIENT_SECRET)"
            );
        }
        Ok(())
    }

    async fn sign_in(&self, nonce: Option<&str>) -> anyhow::Result<GoogleUser> {
        self.require_client()?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.context("loopback bind")?;
        let port = listener.local_addr().context("loopback addr")?.port();
        let redirect = format!("http://127.0.0.1:{port}");
        let state = pkce::random_token(32);
        let verifier = pkce::new_verifier();
        let first = self.cached().map(|s| s.refresh.is_empty()).unwrap_or(true);
        let mut url = url::Url::parse(AUTH_URL).context("authorize url")?;
        {
            let mut q = url.query_pairs_mut();
            q.append_pair("client_id", &self.client_id);
            q.append_pair("redirect_uri", &redirect);
            q.append_pair("response_type", "code");
            q.append_pair("scope", SCOPES);
            q.append_pair("state", &state);
            q.append_pair("code_challenge", &pkce::challenge(&verifier));
            q.append_pair("code_challenge_method", "S256");
            q.append_pair("access_type", "offline");
            if let Some(nonce) = nonce {
                q.append_pair("nonce", nonce);
            }
            // Consent the first time so Google returns a refresh token. Later sign-ins reuse it.
            if first {
                q.append_pair("prompt", "consent");
            }
        }
        let url_s = url.to_string();
        tokio::task::spawn_blocking(move || open::that(&url_s))
            .await
            .context("browser thread")?
            .context("open browser")?;

        let code = tokio::time::timeout(SIGN_IN_TIMEOUT, wait_for_code(&listener, &state))
            .await
            .map_err(|_| anyhow!("sign-in timed out"))??;

        let tr = self
            .token_request(&[
                ("client_id", self.client_id.as_str()),
                ("client_secret", self.client_secret.as_str()),
                ("grant_type", "authorization_code"),
                ("code", code.as_str()),
                ("redirect_uri", redirect.as_str()),
                ("code_verifier", verifier.as_str()),
            ])
            .await?;
        let user = self.user_from_tokens(&tr).await?;
        let refresh = match refresh::refresh_store(tr.refresh_token.as_deref()) {
            refresh::RefreshStore::Rotated(token) => token,
            refresh::RefreshStore::Unchanged => self
                .cached()
                .map(|s| s.refresh)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow!("token response without refresh_token"))?,
        };
        self.keep(StoredSession {
            access: tr.access_token,
            refresh,
            access_exp: refresh::access_expiry(now_unix(), tr.expires_in),
            user: user.clone(),
            identity_token: nonce.and(tr.id_token.clone()),
            identity_nonce: nonce.map(str::to_string),
        })?;
        Ok(user)
    }

    async fn user_from_tokens(&self, tr: &TokenResp) -> anyhow::Result<GoogleUser> {
        if let Some(id) = tr.id_token.as_deref().filter(|s| !s.is_empty())
            && let Ok(user) = id_token::user_from_id_token(id)
            && !user.email.is_empty()
        {
            return Ok(user);
        }
        self.userinfo(&tr.access_token).await
    }

    async fn userinfo(&self, access: &str) -> anyhow::Result<GoogleUser> {
        let resp = self
            .http
            .get(USERINFO_URL)
            .bearer_auth(access)
            .send()
            .await
            .context("userinfo")?;
        let status = resp.status();
        let body = resp.text().await.context("userinfo body")?;
        if !status.is_success() {
            bail!("userinfo http {}: {}", status.as_u16(), body_snip(&body));
        }
        id_token::user_from_json(body.as_bytes()).context("userinfo json")
    }

    async fn access_token(&self) -> anyhow::Result<String> {
        let _guard = self.refresh_lock.lock().await;
        self.ensure_token().await
    }

    async fn ensure_token(&self) -> anyhow::Result<String> {
        let current = self.cached().ok_or_else(|| anyhow!("not signed in"))?;
        if refresh::refresh_decision(current.access_exp, now_unix()) == refresh::RefreshDecision::UseCached {
            return Ok(current.access);
        }
        self.exchange_refresh(&current).await
    }

    async fn exchange_refresh(&self, current: &StoredSession) -> anyhow::Result<String> {
        let sent = current.refresh.clone();
        let tr = self.refresh_request(&sent).await?;
        let user = match tr.id_token.as_deref().filter(|s| !s.is_empty()) {
            Some(id) => id_token::user_from_id_token(id).unwrap_or_else(|_| current.user.clone()),
            None => current.user.clone(),
        };
        let refresh = match refresh::refresh_store(tr.refresh_token.as_deref()) {
            refresh::RefreshStore::Rotated(token) => token,
            refresh::RefreshStore::Unchanged => sent,
        };
        let access = tr.access_token.clone();
        self.keep(StoredSession {
            access: access.clone(),
            refresh,
            access_exp: refresh::access_expiry(now_unix(), tr.expires_in),
            user,
            identity_token: current.identity_token.clone(),
            identity_nonce: current.identity_nonce.clone(),
        })?;
        Ok(access)
    }

    async fn refresh_request(&self, refresh_token: &str) -> anyhow::Result<TokenResp> {
        let form = [
            ("client_id", self.client_id.as_str()),
            ("client_secret", self.client_secret.as_str()),
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
        ];
        let started = std::time::Instant::now();
        let mut pause = Duration::from_millis(500);
        let mut attempt = 0u32;
        loop {
            let left = REFRESH_BUDGET.saturating_sub(started.elapsed());
            match self.token_request_within(&form, left.max(Duration::from_secs(1))).await {
                Ok(tr) => return Ok(tr),
                Err(err) => {
                    let lost = is_lost(&err);
                    if !lost || attempt >= 2 || started.elapsed() + pause >= REFRESH_BUDGET {
                        if is_invalid_grant(&err) {
                            eprintln!("ref-auth: Google refused the refresh token; signed out");
                            let _ = self.sign_out();
                        }
                        return Err(err);
                    }
                    eprintln!("ref-auth: token refresh failed ({err}); retrying");
                    tokio::time::sleep(pause).await;
                    pause = pause.saturating_mul(3);
                    attempt += 1;
                }
            }
        }
    }

    async fn token_request(&self, form: &[(&str, &str)]) -> anyhow::Result<TokenResp> {
        self.token_request_within(form, Duration::from_secs(30)).await
    }

    async fn token_request_within(&self, form: &[(&str, &str)], timeout: Duration) -> anyhow::Result<TokenResp> {
        let resp = self
            .http
            .post(TOKEN_URL)
            .form(form)
            .timeout(timeout)
            .send()
            .await
            .context("POST https://oauth2.googleapis.com/token")?;
        let status = resp.status();
        let body = resp.text().await.context("token body")?;
        if status.is_success() {
            return serde_json::from_str(&body).context("token response");
        }
        Err(token_error(status.as_u16(), &body))
    }
}

fn configured(explicit: &str, env_key: &str) -> String {
    let explicit = explicit.trim();
    if !explicit.is_empty() {
        return explicit.to_string();
    }
    std::env::var(env_key)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_default()
}

fn now_unix() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn body_snip(body: &str) -> String {
    let mut s: String = body.chars().take(300).collect();
    if body.chars().count() > 300 {
        s.push('…');
    }
    s
}

fn token_error(status: u16, body: &str) -> anyhow::Error {
    let v: Value = serde_json::from_str(body).unwrap_or_default();
    let err = v["error"].as_str().unwrap_or("");
    let desc = v["error_description"].as_str().unwrap_or("");
    let detail = if !desc.is_empty() {
        desc.to_string()
    } else if !err.is_empty() {
        err.to_string()
    } else {
        body_snip(body)
    };
    match err {
        "invalid_grant" => anyhow!("invalid_grant: {detail}"),
        "access_denied" => anyhow!("access denied: {detail}"),
        _ => anyhow!("google token http {status}: {detail}"),
    }
}

fn is_invalid_grant(err: &anyhow::Error) -> bool {
    err.to_string().starts_with("invalid_grant")
}

fn transport_failure(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause.downcast_ref::<reqwest::Error>().is_some_and(|e| {
            e.is_timeout() || e.is_connect() || e.is_request() || e.is_body() || e.is_decode()
        })
    })
}

fn is_lost(err: &anyhow::Error) -> bool {
    let text = err.to_string();
    if text.contains("http 502") || text.contains("http 503") || text.contains("http 504") {
        return true;
    }
    transport_failure(err) && !text.contains("invalid_grant") && !text.contains("access denied")
}

async fn wait_for_code(listener: &tokio::net::TcpListener, state: &str) -> anyhow::Result<String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    loop {
        let (mut sock, _) = listener.accept().await.context("loopback accept")?;
        let mut buf = Vec::new();
        let read = async {
            let mut chunk = [0u8; 2048];
            while !buf.windows(4).any(|w| w == b"\r\n\r\n") && buf.len() < 16 * 1024 {
                match sock.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                }
            }
        };
        if tokio::time::timeout(CONN_READ_TIMEOUT, read).await.is_err() {
            continue;
        }
        let head = String::from_utf8_lossy(&buf);
        let outcome = callback::parse_callback(&head, state);
        let (bytes, done) = match &outcome {
            callback::CallbackOutcome::NotCallback => (callback::http_response(404, "Not Found", None), false),
            callback::CallbackOutcome::WrongState => (
                callback::http_response(
                    200,
                    "OK",
                    Some(&callback::failure_page(
                        "This sign-in link expired. Start again from MiRef.",
                        "The sign-in state did not match.",
                    )),
                ),
                false,
            ),
            callback::CallbackOutcome::Code(_) => {
                (callback::http_response(200, "OK", Some(&callback::success_page())), true)
            }
            callback::CallbackOutcome::Denied { error, description } => {
                let detail = if description.is_empty() { error.clone() } else { format!("{error}: {description}") };
                let line = if error == "access_denied" {
                    "Sign-in was cancelled."
                } else {
                    "Something went wrong. Start again from MiRef."
                };
                (callback::http_response(200, "OK", Some(&callback::failure_page(line, &detail))), true)
            }
            callback::CallbackOutcome::MissingCode => (
                callback::http_response(
                    200,
                    "OK",
                    Some(&callback::failure_page(
                        "Something went wrong. Start again from MiRef.",
                        "callback without code",
                    )),
                ),
                true,
            ),
        };
        let _ = sock.write_all(&bytes).await;
        let _ = sock.shutdown().await;
        if !done {
            continue;
        }
        return match outcome {
            callback::CallbackOutcome::Code(code) => Ok(code),
            callback::CallbackOutcome::Denied { error, description } => {
                if description.is_empty() {
                    bail!("{error}")
                } else {
                    bail!("{error}: {description}")
                }
            }
            callback::CallbackOutcome::MissingCode => bail!("callback without code"),
            callback::CallbackOutcome::NotCallback | callback::CallbackOutcome::WrongState => {
                unreachable!("done is false")
            }
        };
    }
}

#[cfg(test)]
mod tests {
    use super::SCOPES;

    #[test]
    fn scopes_are_sign_in_only() {
        assert_eq!(SCOPES, "openid email profile");
    }
}
