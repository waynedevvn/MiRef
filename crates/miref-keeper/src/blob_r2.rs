//! Optional Cloudflare R2 / S3-compatible blob tier behind [`BlobBackend`] (spec §14.2).
//!
//! Write path: blobs commit to local disk first (atomic blake3-verified rename), are marked dirty
//! in memory and batched to `<root>/r2_state.json` on periodic flush, and streamed to the bucket
//! by a background worker with bounded exponential retry backoff. Each upload sends `Content-MD5`
//! and is confirmed via `HEAD` (matching size + ETag/MD5) before being marked evictable; local
//! files are evicted LRU once cached bytes exceed `cache_max_bytes`, and **never** before their
//! current generation has been HEAD-confirmed in the bucket and flushed to `r2_state.json`.
//! Reads hit local disk first and return a lazy reader on a cache miss so the bucket fetch,
//! blake3 verification, and fsynced install happen outside the global keeper lock.
//!
//! Off by default: enabled only when `--r2 <config.json>` is passed to `miref-keeper serve`.

use crate::blobs::{BlobBackend, BlobTierStats, DiskBlobBackend};
use crate::limits::{sync_dir, write_atomic};
use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::Engine as _;
use ref_keep::{decode_hex_exact, encode_hex};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::AsyncWriteExt as _;
use tokio::sync::{mpsc, watch};

const DEFAULT_REGION: &str = "auto";
const DEFAULT_CACHE_MAX_BYTES: u64 = 80 * 1024 * 1024 * 1024; // 80 GiB
const DEFAULT_RETRY_BASE_MS: u64 = 1_000;
const DEFAULT_RETRY_MAX_MS: u64 = 60_000;
const DEFAULT_MAX_UPLOAD_RETRIES: u32 = 10;
const DEFAULT_MANIFEST_FLUSH_MS: u64 = 5_000;
const MAX_FETCH_BYTES: u64 = 512 * 1024 * 1024; // hard cap above 256 MiB max blob
const IO_CHUNK_BYTES: usize = 64 * 1024;
const EMPTY_SHA256_HEX: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

fn default_region() -> String {
    DEFAULT_REGION.to_owned()
}

fn default_cache_max_bytes() -> u64 {
    DEFAULT_CACHE_MAX_BYTES
}

fn default_retry_base_ms() -> u64 {
    DEFAULT_RETRY_BASE_MS
}

fn default_retry_max_ms() -> u64 {
    DEFAULT_RETRY_MAX_MS
}

fn default_max_upload_retries() -> u32 {
    DEFAULT_MAX_UPLOAD_RETRIES
}

fn default_manifest_flush_ms() -> u64 {
    DEFAULT_MANIFEST_FLUSH_MS
}

/// Configuration for the optional R2 / S3 blob tier (`--r2 <file>`, spec §14.2).
///
/// The secret access key is stored in a separate mode-0600 file (`secret_key_file`) and never
/// logged or formatted in `Debug`.
#[derive(Clone, Serialize, Deserialize)]
pub struct R2Config {
    /// S3-compatible endpoint URL, e.g. `https://<account-id>.r2.cloudflarestorage.com`.
    pub endpoint: String,
    /// Bucket name, e.g. `miref-keeper-blobs`.
    pub bucket: String,
    /// S3 access key id.
    pub access_key_id: String,
    /// Path to a file holding the S3 secret access key (whitespace trimmed).
    pub secret_key_file: PathBuf,
    /// Signing region (Cloudflare R2 uses `"auto"`).
    #[serde(default = "default_region")]
    pub region: String,
    /// Optional key prefix inside the bucket (empty by default).
    #[serde(default)]
    pub prefix: String,
    /// Maximum local disk cache size in bytes for committed blobs (default 80 GiB).
    #[serde(default = "default_cache_max_bytes")]
    pub cache_max_bytes: u64,
    /// Initial retry delay in milliseconds after a failed S3 call (default 1000 ms).
    #[serde(default = "default_retry_base_ms")]
    pub retry_base_ms: u64,
    /// Maximum retry delay in milliseconds (default 60000 ms).
    #[serde(default = "default_retry_max_ms")]
    pub retry_max_ms: u64,
    /// Maximum consecutive upload/delete retry attempts before pausing that entry (default 10).
    #[serde(default = "default_max_upload_retries")]
    pub max_upload_retries: u32,
    /// Periodic manifest flush interval in milliseconds (default 5000 ms).
    #[serde(default = "default_manifest_flush_ms")]
    pub manifest_flush_ms: u64,
}

impl fmt::Debug for R2Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("R2Config")
            .field("endpoint", &self.endpoint)
            .field("bucket", &self.bucket)
            .field("access_key_id", &short_str(&self.access_key_id))
            .field("secret_key_file", &self.secret_key_file)
            .field("region", &self.region)
            .field("prefix", &self.prefix)
            .field("cache_max_bytes", &self.cache_max_bytes)
            .field("max_upload_retries", &self.max_upload_retries)
            .field("manifest_flush_ms", &self.manifest_flush_ms)
            .finish()
    }
}

impl R2Config {
    /// Load and validate an R2 JSON config file and verify its secret key file is readable.
    pub fn load_file(path: &Path) -> Result<Self> {
        let raw = fs::read(path).with_context(|| format!("reading R2 config {}", path.display()))?;
        let cfg: Self = serde_json::from_slice(&raw)
            .with_context(|| format!("parsing R2 config JSON {}", path.display()))?;
        cfg.validate()?;
        let _ = cfg.load_secret()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<()> {
        parse_endpoint(&self.endpoint)?;
        ensure!(!self.bucket.trim().is_empty(), "R2 bucket must not be empty");
        ensure!(
            !self.bucket.contains('/') && !self.bucket.chars().any(char::is_whitespace),
            "R2 bucket name contains invalid characters"
        );
        ensure!(!self.access_key_id.trim().is_empty(), "R2 access_key_id must not be empty");
        ensure!(!self.region.trim().is_empty(), "R2 region must not be empty");
        Ok(())
    }

    fn load_secret(&self) -> Result<String> {
        let raw = fs::read_to_string(&self.secret_key_file)
            .with_context(|| format!("reading R2 secret key file {}", self.secret_key_file.display()))?;
        let secret = raw.trim().to_owned();
        ensure!(
            !secret.is_empty(),
            "R2 secret key file {} is empty",
            self.secret_key_file.display()
        );
        Ok(secret)
    }
}

#[derive(Clone, Debug)]
struct ParsedEndpoint {
    base_url: String,
    host: String,
    base_path: String,
}

fn parse_endpoint(raw: &str) -> Result<ParsedEndpoint> {
    let trimmed = raw.trim().trim_end_matches('/');
    let (scheme, rest) = if trimmed.len() >= 8 && trimmed[..8].eq_ignore_ascii_case("https://") {
        ("https", &trimmed[8..])
    } else if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("http://") {
        ("http", &trimmed[7..])
    } else {
        bail!("R2 endpoint must start with https:// or http://");
    };
    ensure!(!rest.is_empty(), "R2 endpoint missing host");
    ensure!(
        !rest.contains('?') && !rest.contains('#') && !rest.chars().any(char::is_whitespace),
        "R2 endpoint must not contain query, fragment, or whitespace"
    );
    let (authority, path_part) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    ensure!(
        !authority.is_empty() && !authority.contains('@'),
        "R2 endpoint has invalid authority"
    );
    // Lowercase host and strip default port so SigV4 Host header matches reqwest.
    let authority_lower = authority.to_ascii_lowercase();
    let host = match (scheme, authority_lower.rsplit_once(':')) {
        ("https", Some((h, "443"))) if !h.contains(':') || h.starts_with('[') => h.to_owned(),
        ("http", Some((h, "80"))) if !h.contains(':') || h.starts_with('[') => h.to_owned(),
        _ => authority_lower.clone(),
    };
    let base_path = path_part.trim_end_matches('/').to_owned();
    let base_url = format!("{scheme}://{authority_lower}{base_path}");
    Ok(ParsedEndpoint {
        base_url,
        host,
        base_path,
    })
}

/// Metadata returned by `S3Client::head_object`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeadMeta {
    pub content_length: Option<u64>,
    pub etag: Option<String>,
}

/// Minimal S3-compatible client using AWS SigV4 and `reqwest` + `rustls` (no AWS SDK).
#[derive(Clone)]
pub struct S3Client {
    http: reqwest::Client,
    endpoint: ParsedEndpoint,
    bucket: String,
    region: String,
    access_key_id: String,
    secret_access_key: String,
}

impl fmt::Debug for S3Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("S3Client")
            .field("endpoint", &self.endpoint.base_url)
            .field("bucket", &self.bucket)
            .field("region", &self.region)
            .field("access_key_id", &short_str(&self.access_key_id))
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SignedHeaders {
    amz_date: String,
    payload_sha256: String,
    authorization: String,
}

impl S3Client {
    pub fn from_config(cfg: &R2Config) -> Result<Self> {
        cfg.validate()?;
        let secret = cfg.load_secret()?;
        let endpoint = parse_endpoint(&cfg.endpoint)?;
        let _ = rustls::crypto::ring::default_provider().install_default();
        let http = reqwest::Client::builder()
            .tls_backend_rustls()
            .user_agent("MiRef-Keeper/0.1")
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(300))
            .build()
            .context("building HTTPS client for R2")?;
        Ok(Self {
            http,
            endpoint,
            bucket: cfg.bucket.clone(),
            region: cfg.region.clone(),
            access_key_id: cfg.access_key_id.clone(),
            secret_access_key: secret,
        })
    }

    fn object_path_and_url(&self, key: &str) -> (String, String) {
        let key = key.trim_start_matches('/');
        let raw_path = if self.endpoint.base_path.is_empty() {
            format!("/{}/{key}", self.bucket)
        } else {
            format!("{}/{}/{key}", self.endpoint.base_path, self.bucket)
        };
        let encoded_path = encode_uri_path(&raw_path);
        let url = format!(
            "{}/{}/{}",
            self.endpoint.base_url,
            encode_uri_segment(&self.bucket),
            encode_uri_path(key)
        );
        (encoded_path, url)
    }

    fn sign(
        &self,
        method: &str,
        canonical_uri: &str,
        payload_sha256: &str,
        content_md5: Option<&str>,
    ) -> SignedHeaders {
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        sign_v4_full(
            method,
            &self.endpoint.host,
            canonical_uri,
            "",
            payload_sha256,
            content_md5,
            &self.region,
            &self.access_key_id,
            &self.secret_access_key,
            now_secs,
        )
    }

    pub async fn put_object(&self, key: &str, body: Vec<u8>) -> Result<()> {
        let payload_sha256 = sha256_hex(&body);
        let md5_bytes = md5_digest(&body);
        let content_md5 = base64::engine::general_purpose::STANDARD.encode(md5_bytes);
        let (canonical_uri, url) = self.object_path_and_url(key);
        let sig = self.sign("PUT", &canonical_uri, &payload_sha256, Some(&content_md5));
        let resp = self
            .http
            .put(&url)
            .header("content-md5", &content_md5)
            .header("x-amz-date", &sig.amz_date)
            .header("x-amz-content-sha256", &sig.payload_sha256)
            .header("authorization", &sig.authorization)
            .header("content-type", "application/octet-stream")
            .body(body)
            .send()
            .await
            .with_context(|| format!("S3 PUT {key}"))?;
        let status = resp.status();
        ensure!(status.is_success(), "S3 PUT {key} failed with HTTP {status}");
        Ok(())
    }

    /// Stream an already-opened, pre-hashed file to S3 without buffering the whole blob in RAM.
    pub async fn put_object_file(
        &self,
        key: &str,
        file: File,
        expected_len: u64,
        payload_sha256: &str,
        md5_bytes: &[u8; 16],
    ) -> Result<()> {
        let content_md5 = base64::engine::general_purpose::STANDARD.encode(md5_bytes);
        let (canonical_uri, url) = self.object_path_and_url(key);
        let sig = self.sign("PUT", &canonical_uri, payload_sha256, Some(&content_md5));
        let body = if expected_len == 0 {
            reqwest::Body::from(Vec::new())
        } else {
            reqwest::Body::from(tokio::fs::File::from_std(file))
        };
        let resp = self
            .http
            .put(&url)
            .header("content-length", expected_len)
            .header("content-md5", &content_md5)
            .header("x-amz-date", &sig.amz_date)
            .header("x-amz-content-sha256", &sig.payload_sha256)
            .header("authorization", &sig.authorization)
            .header("content-type", "application/octet-stream")
            .body(body)
            .send()
            .await
            .with_context(|| format!("S3 PUT {key}"))?;
        let status = resp.status();
        ensure!(status.is_success(), "S3 PUT {key} failed with HTTP {status}");
        Ok(())
    }

    pub async fn get_object(&self, key: &str) -> Result<Option<Vec<u8>>> {
        let (canonical_uri, url) = self.object_path_and_url(key);
        let sig = self.sign("GET", &canonical_uri, EMPTY_SHA256_HEX, None);
        let mut resp = self
            .http
            .get(&url)
            .header("x-amz-date", &sig.amz_date)
            .header("x-amz-content-sha256", &sig.payload_sha256)
            .header("authorization", &sig.authorization)
            .send()
            .await
            .with_context(|| format!("S3 GET {key}"))?;
        let status = resp.status();
        if status.as_u16() == 404 {
            return Ok(None);
        }
        ensure!(status.is_success(), "S3 GET {key} failed with HTTP {status}");
        if let Some(len) = resp.content_length() {
            ensure!(len <= MAX_FETCH_BYTES, "S3 GET {key} response too large ({len})");
        }
        let mut body = Vec::new();
        while let Some(chunk) = resp.chunk().await.with_context(|| format!("reading S3 GET {key}"))? {
            ensure!(
                (body.len() as u64).saturating_add(chunk.len() as u64) <= MAX_FETCH_BYTES,
                "S3 GET {key} exceeded size cap"
            );
            body.extend_from_slice(&chunk);
        }
        Ok(Some(body))
    }

    /// Stream an object directly to `tmp_path`, computing blake3 on the fly and fsyncing before
    /// returning `(bytes_written, blake3_hash)`. Removes `tmp_path` on any error.
    pub async fn get_object_to_file(
        &self,
        key: &str,
        tmp_path: &Path,
        max_bytes: u64,
    ) -> Result<Option<(u64, [u8; 32])>> {
        let cap = max_bytes.min(MAX_FETCH_BYTES);
        let (canonical_uri, url) = self.object_path_and_url(key);
        let sig = self.sign("GET", &canonical_uri, EMPTY_SHA256_HEX, None);
        let mut resp = self
            .http
            .get(&url)
            .header("x-amz-date", &sig.amz_date)
            .header("x-amz-content-sha256", &sig.payload_sha256)
            .header("authorization", &sig.authorization)
            .send()
            .await
            .with_context(|| format!("S3 GET {key}"))?;
        let status = resp.status();
        if status.as_u16() == 404 {
            return Ok(None);
        }
        ensure!(status.is_success(), "S3 GET {key} failed with HTTP {status}");
        if let Some(len) = resp.content_length() {
            ensure!(len <= cap, "S3 GET {key} response too large ({len} > {cap})");
        }

        let res: Result<(u64, [u8; 32])> = async {
            let mut file = tokio::fs::File::create(tmp_path)
                .await
                .with_context(|| format!("creating fetch temp file {}", tmp_path.display()))?;
            let mut hasher = blake3::Hasher::new();
            let mut written: u64 = 0;
            while let Some(chunk) = resp.chunk().await.with_context(|| format!("reading S3 GET {key}"))? {
                written = written.saturating_add(chunk.len() as u64);
                ensure!(written <= cap, "S3 GET {key} exceeded expected size cap ({cap})");
                hasher.update(&chunk);
                file.write_all(&chunk)
                    .await
                    .with_context(|| format!("writing fetch temp file {}", tmp_path.display()))?;
            }
            file.flush().await?;
            file.sync_all().await?;
            Ok((written, *hasher.finalize().as_bytes()))
        }
        .await;

        match res {
            Ok(out) => Ok(Some(out)),
            Err(e) => {
                let _ = fs::remove_file(tmp_path);
                Err(e)
            }
        }
    }

    pub async fn head_object(&self, key: &str) -> Result<Option<HeadMeta>> {
        let (canonical_uri, url) = self.object_path_and_url(key);
        let sig = self.sign("HEAD", &canonical_uri, EMPTY_SHA256_HEX, None);
        let resp = self
            .http
            .head(&url)
            .header("x-amz-date", &sig.amz_date)
            .header("x-amz-content-sha256", &sig.payload_sha256)
            .header("authorization", &sig.authorization)
            .send()
            .await
            .with_context(|| format!("S3 HEAD {key}"))?;
        let status = resp.status();
        if status.as_u16() == 404 {
            return Ok(None);
        }
        ensure!(status.is_success(), "S3 HEAD {key} failed with HTTP {status}");
        let content_length = resp
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok());
        let etag = resp
            .headers()
            .get("etag")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        Ok(Some(HeadMeta { content_length, etag }))
    }

    pub async fn delete_object(&self, key: &str) -> Result<()> {
        let (canonical_uri, url) = self.object_path_and_url(key);
        let sig = self.sign("DELETE", &canonical_uri, EMPTY_SHA256_HEX, None);
        let resp = self
            .http
            .delete(&url)
            .header("x-amz-date", &sig.amz_date)
            .header("x-amz-content-sha256", &sig.payload_sha256)
            .header("authorization", &sig.authorization)
            .send()
            .await
            .with_context(|| format!("S3 DELETE {key}"))?;
        let status = resp.status();
        if status.is_success() || status.as_u16() == 404 {
            return Ok(());
        }
        bail!("S3 DELETE {key} failed with HTTP {status}");
    }
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn sign_v4(
    method: &str,
    host: &str,
    canonical_uri: &str,
    canonical_query: &str,
    payload_sha256: &str,
    region: &str,
    access_key_id: &str,
    secret_access_key: &str,
    unix_secs: u64,
) -> SignedHeaders {
    sign_v4_full(
        method,
        host,
        canonical_uri,
        canonical_query,
        payload_sha256,
        None,
        region,
        access_key_id,
        secret_access_key,
        unix_secs,
    )
}

#[allow(clippy::too_many_arguments)]
fn sign_v4_full(
    method: &str,
    host: &str,
    canonical_uri: &str,
    canonical_query: &str,
    payload_sha256: &str,
    content_md5: Option<&str>,
    region: &str,
    access_key_id: &str,
    secret_access_key: &str,
    unix_secs: u64,
) -> SignedHeaders {
    let (date_stamp, amz_date) = format_amz_time(unix_secs);
    let (signed_headers, canonical_headers) = match content_md5 {
        Some(md5) => (
            "content-md5;host;x-amz-content-sha256;x-amz-date",
            format!(
                "content-md5:{md5}\nhost:{host}\nx-amz-content-sha256:{payload_sha256}\nx-amz-date:{amz_date}\n"
            ),
        ),
        None => (
            "host;x-amz-content-sha256;x-amz-date",
            format!("host:{host}\nx-amz-content-sha256:{payload_sha256}\nx-amz-date:{amz_date}\n"),
        ),
    };
    let canonical_request = format!(
        "{method}\n{canonical_uri}\n{canonical_query}\n{canonical_headers}\n{signed_headers}\n{payload_sha256}"
    );
    let canonical_req_hash = sha256_hex(canonical_request.as_bytes());
    let credential_scope = format!("{date_stamp}/{region}/s3/aws4_request");
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{credential_scope}\n{canonical_req_hash}"
    );

    let mut k_secret = Vec::with_capacity(4 + secret_access_key.len());
    k_secret.extend_from_slice(b"AWS4");
    k_secret.extend_from_slice(secret_access_key.as_bytes());
    let k_date = hmac_sha256(&k_secret, date_stamp.as_bytes());
    let k_region = hmac_sha256(&k_date, region.as_bytes());
    let k_service = hmac_sha256(&k_region, b"s3");
    let k_signing = hmac_sha256(&k_service, b"aws4_request");
    let signature = encode_hex(&hmac_sha256(&k_signing, string_to_sign.as_bytes()));

    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={access_key_id}/{credential_scope}, SignedHeaders={signed_headers}, Signature={signature}"
    );
    SignedHeaders {
        amz_date,
        payload_sha256: payload_sha256.to_owned(),
        authorization,
    }
}

fn sha256_hex(data: &[u8]) -> String {
    let digest: [u8; 32] = Sha256::digest(data).into();
    encode_hex(&digest)
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut k_block = [0u8; BLOCK];
    if key.len() > BLOCK {
        let hashed = Sha256::digest(key);
        k_block[..32].copy_from_slice(&hashed);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; BLOCK];
    let mut opad = [0x5cu8; BLOCK];
    for i in 0..BLOCK {
        ipad[i] ^= k_block[i];
        opad[i] ^= k_block[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(data);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    outer.finalize().into()
}

/// Minimal streaming RFC 1321 MD5 for S3 `Content-MD5` and single-part `ETag` verification.
struct Md5 {
    state: [u32; 4],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

const MD5_S: [u32; 64] = [
    7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22,
    5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20,
    4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
    6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
];

const MD5_K: [u32; 64] = [
    0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee,
    0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
    0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be,
    0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
    0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa,
    0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
    0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
    0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
    0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c,
    0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
    0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05,
    0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
    0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039,
    0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
    0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1,
    0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
];

impl Md5 {
    fn new() -> Self {
        Self {
            state: [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476],
            buf: [0u8; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let block: [u8; 64] = data[..64].try_into().unwrap();
            self.compress(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn finalize(mut self) -> [u8; 16] {
        let bit_len = self.total_len.wrapping_mul(8);
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..].fill(0);
            let block = self.buf;
            self.compress(&block);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&bit_len.to_le_bytes());
        let block = self.buf;
        self.compress(&block);

        let mut out = [0u8; 16];
        for (i, word) in self.state.iter().enumerate() {
            out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_le_bytes());
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut m = [0u32; 16];
        for i in 0..16 {
            m[i] = u32::from_le_bytes(block[i * 4..(i + 1) * 4].try_into().unwrap());
        }
        let [mut a, mut b, mut c, mut d] = self.state;
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | (!b & d), i),
                16..=31 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let temp = d;
            d = c;
            c = b;
            let sum = a
                .wrapping_add(f)
                .wrapping_add(MD5_K[i])
                .wrapping_add(m[g]);
            b = b.wrapping_add(sum.rotate_left(MD5_S[i]));
            a = temp;
        }
        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
    }
}

fn md5_digest(data: &[u8]) -> [u8; 16] {
    let mut h = Md5::new();
    h.update(data);
    h.finalize()
}

fn normalize_strong_etag(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.starts_with("W/") || s.starts_with("w/") {
        return None;
    }
    let unquoted = s
        .strip_prefix('"')
        .and_then(|t| t.strip_suffix('"'))
        .unwrap_or(s);
    if unquoted.is_empty() {
        return None;
    }
    Some(unquoted.to_ascii_lowercase())
}

fn verify_head_confirmation(
    meta: Option<HeadMeta>,
    expected_len: u64,
    expected_md5_hex: &str,
) -> Result<String> {
    let meta = meta.ok_or_else(|| anyhow!("S3 HEAD returned 404 after PUT"))?;
    let actual_len = meta
        .content_length
        .ok_or_else(|| anyhow!("S3 HEAD missing Content-Length header"))?;
    ensure!(
        actual_len == expected_len,
        "S3 HEAD Content-Length {actual_len} != expected {expected_len}"
    );
    let raw_etag = meta
        .etag
        .as_deref()
        .ok_or_else(|| anyhow!("S3 HEAD missing ETag header"))?;
    let etag = normalize_strong_etag(raw_etag)
        .ok_or_else(|| anyhow!("S3 HEAD returned weak or empty ETag {raw_etag:?}"))?;
    ensure!(
        etag == expected_md5_hex,
        "S3 HEAD ETag {etag} != expected MD5 {expected_md5_hex}"
    );
    Ok(etag)
}

/// Format Unix seconds as `(YYYYMMDD, YYYYMMDDTHHMMSSZ)` in UTC.
fn format_amz_time(unix_secs: u64) -> (String, String) {
    let days = (unix_secs / 86_400) as i64;
    let secs_of_day = unix_secs % 86_400;
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;

    // Howard Hinnant's civil_from_days (days since 1970-01-01).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };

    let date = format!("{y:04}{m:02}{d:02}");
    let datetime = format!("{date}T{hour:02}{minute:02}{second:02}Z");
    (date, datetime)
}

fn encode_uri_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn encode_uri_path(path: &str) -> String {
    path.split('/')
        .map(encode_uri_segment)
        .collect::<Vec<_>>()
        .join("/")
}

fn short_str(s: &str) -> String {
    let prefix: String = s.chars().take(6).collect();
    format!("{prefix}...")
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct R2BlobEntry {
    hash: String,
    size: u64,
    /// Monotonically increasing generation bumped on every commit or replace.
    #[serde(default)]
    generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    uploaded_hash: Option<String>,
    /// Generation confirmed in the bucket via PUT + HEAD (size + ETag/MD5 match).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    uploaded_generation: Option<u64>,
    /// Normalized strong ETag confirmed via HEAD.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    uploaded_etag: Option<String>,
    #[serde(default)]
    last_used: u64,
    #[serde(skip)]
    on_disk: bool,
    /// Manifest version at which this generation was confirmed uploaded (0 when loaded from disk).
    #[serde(skip)]
    uploaded_at_version: u64,
}

impl R2BlobEntry {
    fn is_uploaded(&self) -> bool {
        self.uploaded_hash.as_deref() == Some(self.hash.as_str())
            && self.uploaded_generation == Some(self.generation)
            && self.uploaded_etag.is_some()
    }

    /// True only when the file is on disk, its current generation is HEAD-confirmed in R2,
    /// and that confirmation has already been flushed to `r2_state.json`.
    fn is_evictable(&self, flushed_version: u64) -> bool {
        self.on_disk && self.is_uploaded() && self.uploaded_at_version <= flushed_version
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct R2Manifest {
    /// `keep_hex` -> (`id_hex` -> entry).
    #[serde(default)]
    boards: HashMap<String, HashMap<String, R2BlobEntry>>,
    /// S3 object keys queued for deletion after `remove` / `remove_all`.
    #[serde(default)]
    pending_deletes: Vec<String>,
    #[serde(default)]
    clock: u64,
}

#[derive(Clone, Debug)]
struct RetryInfo {
    attempts: u32,
    next_attempt: Instant,
}

struct R2State {
    manifest: R2Manifest,
    /// `(keep_hex, id_hex)` currently undergoing local disk commit/removal; eviction and
    /// upload selection skip these to avoid racing `disk.finish` / `disk.remove`.
    committing: HashSet<(String, String)>,
    upload_retries: HashMap<(String, String), RetryInfo>,
    delete_retries: HashMap<String, RetryInfo>,
    failed_upload_attempts: u64,
    max_upload_retries: u32,
    dirty: bool,
    manifest_version: u64,
    flushed_version: u64,
    manifest_flushes: u64,
}

impl R2State {
    fn new(manifest: R2Manifest, max_upload_retries: u32) -> Self {
        Self {
            manifest,
            committing: HashSet::new(),
            upload_retries: HashMap::new(),
            delete_retries: HashMap::new(),
            failed_upload_attempts: 0,
            max_upload_retries: max_upload_retries.max(1),
            dirty: false,
            manifest_version: 0,
            flushed_version: 0,
            manifest_flushes: 0,
        }
    }

    fn touch_clock(&mut self) -> u64 {
        self.manifest.clock = self.manifest.clock.saturating_add(1);
        self.manifest.clock
    }

    fn mark_dirty(&mut self) {
        self.manifest_version = self.manifest_version.saturating_add(1);
        self.dirty = true;
    }

    fn local_cache_bytes(&self) -> u64 {
        self.manifest
            .boards
            .values()
            .flat_map(|b| b.values())
            .filter(|e| e.on_disk)
            .fold(0u64, |acc, e| acc.saturating_add(e.size))
    }

    fn pending_upload_count(&self) -> usize {
        self.manifest
            .boards
            .values()
            .flat_map(|b| b.values())
            .filter(|e| e.on_disk && !e.is_uploaded())
            .count()
    }

    fn exhausted_upload_count(&self) -> usize {
        let mut count = 0usize;
        for (keep_hex, board) in &self.manifest.boards {
            for (id_hex, entry) in board {
                if !entry.on_disk || entry.is_uploaded() {
                    continue;
                }
                if self
                    .upload_retries
                    .get(&(keep_hex.clone(), id_hex.clone()))
                    .is_some_and(|info| info.attempts >= self.max_upload_retries)
                {
                    count += 1;
                }
            }
        }
        count
    }

    fn tier_stats(&self) -> BlobTierStats {
        BlobTierStats {
            pending_uploads: self.pending_upload_count() as u64,
            failed_upload_attempts: self.failed_upload_attempts,
            exhausted_uploads: self.exhausted_upload_count() as u64,
            local_cache_bytes: self.local_cache_bytes(),
        }
    }
}

/// RAII guard marking `(keep_hex, id_hex)` as committing across `disk.finish` / `disk.remove`.
struct CommitGuard {
    state: Arc<Mutex<R2State>>,
    key: (String, String),
    active: bool,
}

impl CommitGuard {
    fn enter(state: Arc<Mutex<R2State>>, keep_hex: String, id_hex: String) -> Self {
        let key = (keep_hex, id_hex);
        {
            let mut st = state.lock().expect("r2 state mutex poisoned");
            st.committing.insert(key.clone());
        }
        Self { state, key, active: true }
    }

    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for CommitGuard {
    fn drop(&mut self) {
        if self.active
            && let Ok(mut st) = self.state.lock()
        {
            st.committing.remove(&self.key);
        }
    }
}

enum WorkerCmd {
    Wake,
    FetchToFile {
        key: String,
        tmp_path: PathBuf,
        max_bytes: u64,
        reply: std::sync::mpsc::SyncSender<Result<Option<(u64, [u8; 32])>>>,
    },
}

/// R2-tiered [`BlobBackend`]: local disk write + background S3 upload with HEAD confirmation +
/// LRU disk eviction + lazy on-miss S3 fetch outside the global keeper lock.
pub struct R2BlobBackend {
    disk: Arc<DiskBlobBackend>,
    root: PathBuf,
    prefix: String,
    cache_max_bytes: u64,
    state: Arc<Mutex<R2State>>,
    state_cv: Arc<Condvar>,
    flush_lock: Arc<Mutex<()>>,
    cmd_tx: mpsc::UnboundedSender<WorkerCmd>,
    shutdown_tx: watch::Sender<bool>,
    worker: Mutex<Option<std::thread::JoinHandle<()>>>,
    fetch_seq: Arc<AtomicU64>,
}

impl R2BlobBackend {
    /// Open an R2-tiered blob backend rooted at `root`, reconcile `<root>/r2_state.json` against
    /// on-disk blobs, and start the background copy/delete worker.
    pub fn open(root: impl Into<PathBuf>, cfg: R2Config) -> Result<Self> {
        let root = root.into();
        let s3 = S3Client::from_config(&cfg)?;
        let disk = Arc::new(DiskBlobBackend::new(&root));
        let prefix = cfg.prefix.trim_matches('/').to_owned();
        let cache_max_bytes = cfg.cache_max_bytes;
        let retry_base = Duration::from_millis(cfg.retry_base_ms.max(1));
        let retry_max = Duration::from_millis(cfg.retry_max_ms.max(cfg.retry_base_ms.max(1)));
        let max_upload_retries = cfg.max_upload_retries.max(1);
        let manifest_flush_interval = Duration::from_millis(cfg.manifest_flush_ms.max(1));

        let manifest = load_and_reconcile_manifest(&root, &disk, &prefix)?;
        let mut r2_state = R2State::new(manifest, max_upload_retries);
        evict_to_budget_locked(&mut r2_state, &disk, cache_max_bytes, None);

        let state = Arc::new(Mutex::new(r2_state));
        let state_cv = Arc::new(Condvar::new());
        let flush_lock = Arc::new(Mutex::new(()));
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        let w_root = root.clone();
        let w_disk = Arc::clone(&disk);
        let w_state = Arc::clone(&state);
        let w_cv = Arc::clone(&state_cv);
        let w_flush = Arc::clone(&flush_lock);
        let w_prefix = prefix.clone();

        let worker = std::thread::Builder::new()
            .name("miref-r2-worker".into())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(e) => {
                        eprintln!("miref-keeper: r2 worker runtime failed: {e:#}");
                        return;
                    }
                };
                rt.block_on(run_worker(
                    s3,
                    w_root,
                    w_disk,
                    w_prefix,
                    cache_max_bytes,
                    retry_base,
                    retry_max,
                    max_upload_retries,
                    manifest_flush_interval,
                    w_state,
                    w_cv,
                    w_flush,
                    cmd_rx,
                    shutdown_rx,
                ));
            })
            .context("spawning R2 background worker thread")?;

        let _ = cmd_tx.send(WorkerCmd::Wake);

        Ok(Self {
            disk,
            root,
            prefix,
            cache_max_bytes,
            state,
            state_cv,
            flush_lock,
            cmd_tx,
            shutdown_tx,
            worker: Mutex::new(Some(worker)),
            fetch_seq: Arc::new(AtomicU64::new(1)),
        })
    }

    /// Stop the background worker cleanly, flush any dirty manifest, and join its thread (idempotent).
    pub fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
        let _ = self.cmd_tx.send(WorkerCmd::Wake);
        if let Ok(mut slot) = self.worker.lock()
            && let Some(handle) = slot.take()
        {
            let _ = handle.join();
        }
        let _ = self.flush_manifest();
    }

    /// Flush `r2_state.json` to disk with fsync if dirty. Returns `true` if a write occurred.
    pub fn flush_manifest(&self) -> Result<bool> {
        let flushed = flush_manifest_inner(&self.root, &self.state, &self.state_cv, &self.flush_lock)?;
        if flushed {
            let mut st = self.state.lock().expect("r2 state mutex poisoned");
            evict_to_budget_locked(&mut st, &self.disk, self.cache_max_bytes, None);
            self.state_cv.notify_all();
        }
        Ok(flushed)
    }

    /// Bytes of committed blobs currently cached on local disk across all boards.
    pub fn local_cache_bytes(&self) -> u64 {
        self.state.lock().expect("r2 state mutex poisoned").local_cache_bytes()
    }

    /// Number of committed blobs waiting to be uploaded to R2.
    pub fn pending_upload_count(&self) -> usize {
        self.state.lock().expect("r2 state mutex poisoned").pending_upload_count()
    }

    /// Number of failed upload / HEAD confirmation attempts since startup.
    pub fn failed_upload_attempts(&self) -> u64 {
        self.state.lock().expect("r2 state mutex poisoned").failed_upload_attempts
    }

    /// True if `(keep, id)` is currently present in the local disk cache.
    pub fn is_on_disk(&self, keep: &[u8; 16], id: &[u8; 16]) -> bool {
        let keep_hex = encode_hex(keep);
        let id_hex = encode_hex(id);
        let st = self.state.lock().expect("r2 state mutex poisoned");
        st.manifest
            .boards
            .get(&keep_hex)
            .and_then(|b| b.get(&id_hex))
            .is_some_and(|e| e.on_disk)
    }

    /// True if the current generation of `(keep, id)` has been HEAD-confirmed in R2.
    pub fn is_uploaded(&self, keep: &[u8; 16], id: &[u8; 16]) -> bool {
        let keep_hex = encode_hex(keep);
        let id_hex = encode_hex(id);
        let st = self.state.lock().expect("r2 state mutex poisoned");
        st.manifest
            .boards
            .get(&keep_hex)
            .and_then(|b| b.get(&id_hex))
            .is_some_and(R2BlobEntry::is_uploaded)
    }
}

impl Drop for R2BlobBackend {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Lazy reader returned on a local cache miss so the bucket GET, hash verification, and
/// fsynced local install happen on the first `read()` outside the global `Keeper` mutex.
struct LazyR2Reader {
    disk: Arc<DiskBlobBackend>,
    state: Arc<Mutex<R2State>>,
    state_cv: Arc<Condvar>,
    cmd_tx: mpsc::UnboundedSender<WorkerCmd>,
    fetch_seq: Arc<AtomicU64>,
    cache_max_bytes: u64,
    keep: [u8; 16],
    id: [u8; 16],
    keep_hex: String,
    id_hex: String,
    s3_key: String,
    expected_hash_hex: String,
    expected_hash: [u8; 32],
    expected_size: u64,
    expected_generation: u64,
    offset: u64,
    file: Option<File>,
}

impl LazyR2Reader {
    fn ensure_ready(&mut self) -> io::Result<&mut File> {
        if self.file.is_some() {
            return Ok(self.file.as_mut().unwrap());
        }

        let local_path = self.disk.blob_path(&self.keep, &self.id);

        // Fast path: another concurrent reader may have already fetched and installed this exact
        // generation while we were queued.
        {
            let st = self.state.lock().expect("r2 state mutex poisoned");
            let ready_on_disk = st
                .manifest
                .boards
                .get(&self.keep_hex)
                .and_then(|b| b.get(&self.id_hex))
                .is_some_and(|e| {
                    e.on_disk && e.hash == self.expected_hash_hex && e.generation == self.expected_generation
                });
            if ready_on_disk && let Ok(mut f) = File::open(&local_path) {
                let len = f.metadata()?.len();
                if len == self.expected_size && self.offset <= len {
                    f.seek(SeekFrom::Start(self.offset))?;
                    self.file = Some(f);
                    return Ok(self.file.as_mut().unwrap());
                }
            }
        }

        // Stream directly from R2 into a temp file outside any lock, verifying size + blake3.
        let dir = self.disk.blobs_dir(&self.keep);
        fs::create_dir_all(&dir)?;
        let seq = self.fetch_seq.fetch_add(1, Ordering::Relaxed);
        let tmp_path = dir.join(format!(".fetch-{}-{seq}.tmp", self.id_hex));

        let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
        self.cmd_tx
            .send(WorkerCmd::FetchToFile {
                key: self.s3_key.clone(),
                tmp_path: tmp_path.clone(),
                max_bytes: self.expected_size,
                reply: reply_tx,
            })
            .map_err(|_| io::Error::other("R2 worker is stopped"))?;

        let fetch_res = reply_rx
            .recv()
            .map_err(|_| {
                let _ = fs::remove_file(&tmp_path);
                io::Error::other("R2 fetch cancelled")
            })?
            .map_err(|e| {
                let _ = fs::remove_file(&tmp_path);
                io::Error::other(format!("{e:#}"))
            })?;

        let Some((written_len, actual_hash)) = fetch_res else {
            let _ = fs::remove_file(&tmp_path);
            return Err(io::Error::new(io::ErrorKind::NotFound, "blob missing in R2 bucket"));
        };

        if written_len != self.expected_size {
            let _ = fs::remove_file(&tmp_path);
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("R2 blob length {written_len} does not match expected {}", self.expected_size),
            ));
        }
        if actual_hash != self.expected_hash {
            let _ = fs::remove_file(&tmp_path);
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "R2 blob ciphertext hash mismatch",
            ));
        }

        // Take the R2 state lock briefly to verify the entry still matches, rename atomically,
        // open our file descriptor before eviction can touch it, and trim cache over budget.
        let mut f = {
            let mut st = self.state.lock().expect("r2 state mutex poisoned");
            let key_pair = (self.keep_hex.clone(), self.id_hex.clone());
            let still_matches = !st.committing.contains(&key_pair)
                && st
                    .manifest
                    .boards
                    .get(&self.keep_hex)
                    .and_then(|b| b.get(&self.id_hex))
                    .is_some_and(|e| {
                        e.hash == self.expected_hash_hex && e.generation == self.expected_generation
                    });

            if !still_matches {
                let _ = fs::remove_file(&tmp_path);
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "blob changed or removed during R2 fetch",
                ));
            }

            let already_on_disk = st
                .manifest
                .boards
                .get(&self.keep_hex)
                .and_then(|b| b.get(&self.id_hex))
                .is_some_and(|e| e.on_disk)
                && local_path.exists();

            if already_on_disk {
                let _ = fs::remove_file(&tmp_path);
            } else {
                fs::rename(&tmp_path, &local_path)?;
                let _ = sync_dir(&dir);
            }

            let clock = st.touch_clock();
            if let Some(e) = st
                .manifest
                .boards
                .get_mut(&self.keep_hex)
                .and_then(|b| b.get_mut(&self.id_hex))
            {
                e.on_disk = true;
                e.last_used = clock;
            }
            let opened = File::open(&local_path)?;
            evict_to_budget_locked(
                &mut st,
                &self.disk,
                self.cache_max_bytes,
                Some((&self.keep_hex, &self.id_hex)),
            );
            self.state_cv.notify_all();
            opened
        };

        f.seek(SeekFrom::Start(self.offset))?;
        self.file = Some(f);
        Ok(self.file.as_mut().unwrap())
    }
}

impl Read for LazyR2Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let f = self.ensure_ready()?;
        f.read(buf)
    }
}

fn state_path(root: &Path) -> PathBuf {
    root.join("r2_state.json")
}

fn corrupt_backup_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".bak");
    PathBuf::from(name)
}

fn save_manifest(root: &Path, manifest: &R2Manifest) -> Result<()> {
    let bytes = serde_json::to_vec(manifest)?;
    write_atomic(&state_path(root), &bytes, true)
}

fn flush_manifest_inner(
    root: &Path,
    state: &Mutex<R2State>,
    state_cv: &Condvar,
    flush_lock: &Mutex<()>,
) -> Result<bool> {
    let _flush_guard = flush_lock.lock().expect("r2 flush mutex poisoned");
    let (manifest, version) = {
        let st = state.lock().expect("r2 state mutex poisoned");
        if !st.dirty {
            return Ok(false);
        }
        (st.manifest.clone(), st.manifest_version)
    };

    if root.exists() {
        save_manifest(root, &manifest)?;
    }

    let mut st = state.lock().expect("r2 state mutex poisoned");
    st.flushed_version = st.flushed_version.max(version);
    if st.manifest_version == version {
        st.dirty = false;
    }
    st.manifest_flushes = st.manifest_flushes.saturating_add(1);
    state_cv.notify_all();
    Ok(true)
}

fn object_key_hex(prefix: &str, keep_hex: &str, id_hex: &str) -> String {
    if prefix.is_empty() {
        format!("boards/{keep_hex}/blobs/{id_hex}")
    } else {
        format!("{prefix}/boards/{keep_hex}/blobs/{id_hex}")
    }
}

fn list_board_dirs(root: &Path) -> Result<Vec<[u8; 16]>> {
    let boards_dir = root.join("boards");
    if !boards_dir.exists() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for entry in fs::read_dir(&boards_dir)? {
        let entry = entry?;
        if !entry.metadata()?.is_dir() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if let Ok(keep_id) = decode_hex_exact::<16>(&name) {
            out.push(keep_id);
        }
    }
    out.sort_unstable();
    Ok(out)
}

fn validate_manifest(manifest: &R2Manifest) -> Result<()> {
    for (keep_hex, board) in &manifest.boards {
        decode_hex_exact::<16>(keep_hex)
            .with_context(|| format!("invalid board keep id {keep_hex:?} in r2_state.json"))?;
        for (id_hex, entry) in board {
            decode_hex_exact::<16>(id_hex)
                .with_context(|| format!("invalid blob id {id_hex:?} in r2_state.json"))?;
            decode_hex_exact::<32>(&entry.hash)
                .with_context(|| format!("invalid blob hash {:?} in r2_state.json", entry.hash))?;
        }
    }
    Ok(())
}

fn cleanup_stale_fetch_tmps(disk: &DiskBlobBackend, keep: &[u8; 16]) {
    let dir = disk.blobs_dir(keep);
    let Ok(entries) = fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if name.starts_with(".fetch-") {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn load_and_reconcile_manifest(root: &Path, disk: &DiskBlobBackend, prefix: &str) -> Result<R2Manifest> {
    let path = state_path(root);
    let mut manifest = if path.exists() {
        let raw = fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
        let parsed = serde_json::from_slice::<R2Manifest>(&raw)
            .map_err(anyhow::Error::from)
            .and_then(|m| {
                validate_manifest(&m)?;
                Ok(m)
            });
        match parsed {
            Ok(m) => m,
            Err(err) => {
                let bak_path = corrupt_backup_path(&path);
                match write_atomic(&bak_path, &raw, true) {
                    Ok(()) => bail!(
                        "corrupt R2 state file {} (saved backup to {}): {err}; refusing to start R2 tier",
                        path.display(),
                        bak_path.display()
                    ),
                    Err(bak_err) => bail!(
                        "corrupt R2 state file {} (failed to save .bak: {bak_err}): {err}; refusing to start R2 tier",
                        path.display()
                    ),
                }
            }
        }
    } else {
        R2Manifest::default()
    };
    let mut dirty = false;

    // Every loaded entry starts with `on_disk = false` until confirmed by disk scan, and
    // `uploaded_at_version = 0` because anything loaded from r2_state.json is already durable.
    for board in manifest.boards.values_mut() {
        for entry in board.values_mut() {
            entry.on_disk = false;
            entry.uploaded_at_version = 0;
        }
    }

    let mut existing_boards = HashSet::new();
    for keep in list_board_dirs(root)? {
        cleanup_stale_fetch_tmps(disk, &keep);
        let keep_hex = encode_hex(&keep);
        existing_boards.insert(keep_hex.clone());
        let disk_blobs = disk.load_disk_blobs(&keep)?;
        if disk_blobs.is_empty() {
            continue;
        }
        let board_map = manifest.boards.entry(keep_hex).or_default();
        for (id, hash, size) in disk_blobs {
            let id_hex = encode_hex(&id);
            let hash_hex = encode_hex(&hash);
            match board_map.get_mut(&id_hex) {
                Some(entry) => {
                    if entry.hash == hash_hex && entry.size == size {
                        entry.on_disk = true;
                    } else {
                        entry.hash = hash_hex;
                        entry.size = size;
                        entry.generation = entry.generation.saturating_add(1);
                        entry.on_disk = true;
                        dirty = true;
                    }
                }
                None => {
                    manifest.clock = manifest.clock.saturating_add(1);
                    board_map.insert(
                        id_hex,
                        R2BlobEntry {
                            hash: hash_hex,
                            size,
                            generation: 1,
                            uploaded_hash: None,
                            uploaded_generation: None,
                            uploaded_etag: None,
                            last_used: manifest.clock,
                            on_disk: true,
                            uploaded_at_version: 0,
                        },
                    );
                    dirty = true;
                }
            }
        }
    }

    // Reconcile entries missing from local disk: keep uploaded (evicted) blobs for live boards;
    // enqueue remote deletes for boards removed offline (`miref-keeper rm`).
    let mut dead_boards = Vec::new();
    for (keep_hex, board_map) in &mut manifest.boards {
        if !existing_boards.contains(keep_hex) && !disk.root().join("boards").join(keep_hex).exists() {
            for (id_hex, entry) in board_map.iter() {
                if entry.uploaded_hash.is_some() {
                    let key = object_key_hex(prefix, keep_hex, id_hex);
                    if !manifest.pending_deletes.contains(&key) {
                        manifest.pending_deletes.push(key);
                    }
                }
            }
            dead_boards.push(keep_hex.clone());
            dirty = true;
            continue;
        }
        let mut drop_ids = Vec::new();
        for (id_hex, entry) in board_map.iter() {
            if !entry.on_disk && !entry.is_uploaded() {
                if entry.uploaded_hash.is_some() {
                    let key = object_key_hex(prefix, keep_hex, id_hex);
                    if !manifest.pending_deletes.contains(&key) {
                        manifest.pending_deletes.push(key);
                    }
                }
                drop_ids.push(id_hex.clone());
            }
        }
        if !drop_ids.is_empty() {
            for id_hex in drop_ids {
                board_map.remove(&id_hex);
            }
            dirty = true;
        }
    }
    for k in dead_boards {
        manifest.boards.remove(&k);
    }

    if dirty && root.exists() {
        save_manifest(root, &manifest)?;
    }
    Ok(manifest)
}

/// Evict oldest cached blobs whose current generation is HEAD-confirmed in R2 and flushed to
/// `r2_state.json`, until local cache bytes are within `cache_max_bytes`. Never evicts an entry
/// that is committing, unconfirmed, or not yet durably recorded in the manifest.
fn evict_to_budget_locked(
    state: &mut R2State,
    disk: &DiskBlobBackend,
    cache_max_bytes: u64,
    protect: Option<(&str, &str)>,
) {
    let mut local_bytes = state.local_cache_bytes();
    if local_bytes <= cache_max_bytes {
        return;
    }

    let flushed_version = state.flushed_version;
    let mut candidates: Vec<(u64, String, String, u64)> = Vec::new();
    for (keep_hex, board) in &state.manifest.boards {
        for (id_hex, entry) in board {
            if !entry.is_evictable(flushed_version) {
                continue;
            }
            if state.committing.contains(&(keep_hex.clone(), id_hex.clone())) {
                continue;
            }
            if protect.is_some_and(|(pk, pi)| pk == keep_hex && pi == id_hex) {
                continue;
            }
            candidates.push((entry.last_used, keep_hex.clone(), id_hex.clone(), entry.size));
        }
    }
    candidates.sort_unstable_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
    });

    for (_, keep_hex, id_hex, size) in candidates {
        if local_bytes <= cache_max_bytes {
            break;
        }
        let Ok(keep) = decode_hex_exact::<16>(&keep_hex) else {
            continue;
        };
        let Ok(id) = decode_hex_exact::<16>(&id_hex) else {
            continue;
        };
        let path = disk.blob_path(&keep, &id);
        match fs::metadata(&path) {
            Ok(meta) if meta.len() != size => {
                // Unexpected size on disk: refuse to delete an unconfirmed file.
                continue;
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(_) => continue,
        }
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(_) => continue,
        }
        if let Some(entry) = state
            .manifest
            .boards
            .get_mut(&keep_hex)
            .and_then(|b| b.get_mut(&id_hex))
        {
            entry.on_disk = false;
            local_bytes = local_bytes.saturating_sub(size);
        }
    }
}

enum PrepUpload {
    Ready {
        file: File,
        len: u64,
        sha256_hex: String,
        md5_bytes: [u8; 16],
    },
    NotFound,
    HashMismatch,
    SizeMismatch {
        actual: u64,
        expected: u64,
    },
    IoErr(anyhow::Error),
}

/// Stream-hash a local blob in 64 KiB chunks (blake3 + sha256 + md5), verify blake3 and size,
/// rewind the same open file descriptor to 0, and return it ready for streaming S3 PUT.
fn prepare_upload_file(path: &Path, expected_hash: &[u8; 32], expected_size: u64) -> PrepUpload {
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return PrepUpload::NotFound,
        Err(e) => return PrepUpload::IoErr(e.into()),
    };
    let mut blake = blake3::Hasher::new();
    let mut sha = Sha256::new();
    let mut md5 = Md5::new();
    let mut buf = [0u8; IO_CHUNK_BYTES];
    let mut len: u64 = 0;
    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                let chunk = &buf[..n];
                len = len.saturating_add(n as u64);
                blake.update(chunk);
                sha.update(chunk);
                md5.update(chunk);
            }
            Err(e) => return PrepUpload::IoErr(e.into()),
        }
    }
    if len != expected_size {
        return PrepUpload::SizeMismatch { actual: len, expected: expected_size };
    }
    if blake.finalize().as_bytes() != expected_hash {
        return PrepUpload::HashMismatch;
    }
    if let Err(e) = file.seek(SeekFrom::Start(0)) {
        return PrepUpload::IoErr(e.into());
    }
    let sha256_bytes: [u8; 32] = sha.finalize().into();
    PrepUpload::Ready {
        file,
        len,
        sha256_hex: encode_hex(&sha256_bytes),
        md5_bytes: md5.finalize(),
    }
}

fn handle_missing_upload_file(
    state: &Mutex<R2State>,
    state_cv: &Condvar,
    keep_hex: &str,
    id_hex: &str,
    generation: u64,
) {
    let mut st = state.lock().expect("r2 state mutex poisoned");
    if st.committing.contains(&(keep_hex.to_owned(), id_hex.to_owned())) {
        return;
    }
    let action = st
        .manifest
        .boards
        .get(keep_hex)
        .and_then(|b| b.get(id_hex))
        .and_then(|e| {
            if e.generation != generation {
                None
            } else if e.uploaded_hash.is_none() {
                Some(true) // drop never-uploaded entry
            } else {
                Some(false) // keep entry for previous remote version, mark off-disk
            }
        });
    match action {
        Some(true) => {
            if let Some(board) = st.manifest.boards.get_mut(keep_hex) {
                board.remove(id_hex);
                if board.is_empty() {
                    st.manifest.boards.remove(keep_hex);
                }
            }
            st.upload_retries.remove(&(keep_hex.to_owned(), id_hex.to_owned()));
            st.mark_dirty();
            state_cv.notify_all();
        }
        Some(false) => {
            if let Some(e) = st
                .manifest
                .boards
                .get_mut(keep_hex)
                .and_then(|b| b.get_mut(id_hex))
            {
                e.on_disk = false;
            }
            st.upload_retries.remove(&(keep_hex.to_owned(), id_hex.to_owned()));
            st.mark_dirty();
            state_cv.notify_all();
        }
        None => {}
    }
}

fn is_entry_still_current(
    state: &Mutex<R2State>,
    keep_hex: &str,
    id_hex: &str,
    generation: u64,
) -> bool {
    let st = state.lock().expect("r2 state mutex poisoned");
    if st.committing.contains(&(keep_hex.to_owned(), id_hex.to_owned())) {
        return false;
    }
    st.manifest
        .boards
        .get(keep_hex)
        .and_then(|b| b.get(id_hex))
        .is_some_and(|e| e.generation == generation)
}

#[allow(clippy::too_many_arguments)]
async fn flush_and_evict_async(
    root: &Path,
    disk: &Arc<DiskBlobBackend>,
    cache_max_bytes: u64,
    state: &Arc<Mutex<R2State>>,
    state_cv: &Arc<Condvar>,
    flush_lock: &Arc<Mutex<()>>,
) {
    let dirty = state.lock().expect("r2 state mutex poisoned").dirty;
    if !dirty {
        return;
    }
    let f_root = root.to_path_buf();
    let f_state = Arc::clone(state);
    let f_cv = Arc::clone(state_cv);
    let f_lock = Arc::clone(flush_lock);
    match tokio::task::spawn_blocking(move || flush_manifest_inner(&f_root, &f_state, &f_cv, &f_lock)).await {
        Ok(Ok(true)) => {
            let mut st = state.lock().expect("r2 state mutex poisoned");
            evict_to_budget_locked(&mut st, disk, cache_max_bytes, None);
            state_cv.notify_all();
        }
        Ok(Ok(false)) => {}
        Ok(Err(e)) => eprintln!("miref-keeper: r2 manifest flush failed: {e:#}"),
        Err(e) => eprintln!("miref-keeper: r2 manifest flush task failed: {e:#}"),
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_worker(
    s3: S3Client,
    root: PathBuf,
    disk: Arc<DiskBlobBackend>,
    prefix: String,
    cache_max_bytes: u64,
    retry_base: Duration,
    retry_max: Duration,
    max_upload_retries: u32,
    manifest_flush_interval: Duration,
    state: Arc<Mutex<R2State>>,
    state_cv: Arc<Condvar>,
    flush_lock: Arc<Mutex<()>>,
    mut cmd_rx: mpsc::UnboundedReceiver<WorkerCmd>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let wake_notify = Arc::new(tokio::sync::Notify::new());
    let pump_notify = Arc::clone(&wake_notify);
    let pump_s3 = s3.clone();
    let mut pump_shutdown = shutdown_rx.clone();

    // Command pump: dispatches on-demand streaming Fetch calls concurrently so cache misses
    // never stall behind background uploads or retry backoffs.
    let pump = tokio::spawn(async move {
        loop {
            tokio::select! {
                changed = pump_shutdown.changed() => {
                    if changed.is_err() || *pump_shutdown.borrow() {
                        break;
                    }
                }
                cmd = cmd_rx.recv() => {
                    match cmd {
                        Some(WorkerCmd::Wake) => pump_notify.notify_one(),
                        Some(WorkerCmd::FetchToFile { key, tmp_path, max_bytes, reply }) => {
                            let client = pump_s3.clone();
                            let mut task_shutdown = pump_shutdown.clone();
                            tokio::spawn(async move {
                                tokio::select! {
                                    changed = task_shutdown.changed() => {
                                        if changed.is_err() || *task_shutdown.borrow() {
                                            let _ = fs::remove_file(&tmp_path);
                                        }
                                    }
                                    res = client.get_object_to_file(&key, &tmp_path, max_bytes) => {
                                        let _ = reply.send(res);
                                    }
                                }
                            });
                        }
                        None => break,
                    }
                }
            }
        }
    });

    let mut flush_tick = tokio::time::interval(manifest_flush_interval);
    flush_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    flush_tick.tick().await;
    let mut last_flush = Instant::now();

    loop {
        if *shutdown_rx.borrow() {
            break;
        }

        if last_flush.elapsed() >= manifest_flush_interval {
            flush_and_evict_async(&root, &disk, cache_max_bytes, &state, &state_cv, &flush_lock).await;
            last_flush = Instant::now();
        }

        let work = pick_next_work(&state, Instant::now(), max_upload_retries);
        match work {
            NextWork::Delete(key) => {
                let res = tokio::select! {
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                        continue;
                    }
                    r = s3.delete_object(&key) => r,
                };
                match res {
                    Ok(()) => {
                        let mut st = state.lock().expect("r2 state mutex poisoned");
                        st.manifest.pending_deletes.retain(|k| k != &key);
                        st.delete_retries.remove(&key);
                        st.mark_dirty();
                        state_cv.notify_all();
                    }
                    Err(e) => {
                        eprintln!("miref-keeper: r2 delete failed: {e:#}");
                        let mut st = state.lock().expect("r2 state mutex poisoned");
                        let info = st.delete_retries.entry(key).or_insert(RetryInfo {
                            attempts: 0,
                            next_attempt: Instant::now(),
                        });
                        info.attempts = info.attempts.saturating_add(1);
                        info.next_attempt = Instant::now() + backoff_delay(retry_base, retry_max, info.attempts);
                        state_cv.notify_all();
                    }
                }
                tokio::task::yield_now().await;
            }
            NextWork::Upload { keep_hex, id_hex, hash_hex, generation, size } => {
                let s3_key = object_key_hex(&prefix, &keep_hex, &id_hex);
                let prep_path = match (decode_hex_exact::<16>(&keep_hex), decode_hex_exact::<16>(&id_hex)) {
                    (Ok(keep), Ok(id)) => disk.blob_path(&keep, &id),
                    _ => {
                        record_upload_failure(&state, &state_cv, keep_hex, id_hex, retry_base, retry_max);
                        tokio::task::yield_now().await;
                        continue;
                    }
                };
                let expected_hash = match decode_hex_exact::<32>(&hash_hex) {
                    Ok(h) => h,
                    Err(_) => {
                        record_upload_failure(&state, &state_cv, keep_hex, id_hex, retry_base, retry_max);
                        tokio::task::yield_now().await;
                        continue;
                    }
                };

                let prep = tokio::select! {
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                        continue;
                    }
                    res = tokio::task::spawn_blocking(move || prepare_upload_file(&prep_path, &expected_hash, size)) => {
                        match res {
                            Ok(p) => p,
                            Err(e) => PrepUpload::IoErr(anyhow!("prepare_upload_file join error: {e}")),
                        }
                    }
                };

                let (file, len, sha256_hex, md5_bytes) = match prep {
                    PrepUpload::Ready { file, len, sha256_hex, md5_bytes } => {
                        (file, len, sha256_hex, md5_bytes)
                    }
                    PrepUpload::NotFound => {
                        handle_missing_upload_file(&state, &state_cv, &keep_hex, &id_hex, generation);
                        tokio::task::yield_now().await;
                        continue;
                    }
                    PrepUpload::HashMismatch => {
                        if is_entry_still_current(&state, &keep_hex, &id_hex, generation) {
                            eprintln!(
                                "miref-keeper: local blob {}/{} failed blake3 check before r2 upload",
                                &keep_hex[..8],
                                &id_hex[..8]
                            );
                            record_upload_failure(&state, &state_cv, keep_hex, id_hex, retry_base, retry_max);
                        }
                        tokio::task::yield_now().await;
                        continue;
                    }
                    PrepUpload::SizeMismatch { actual, expected } => {
                        if is_entry_still_current(&state, &keep_hex, &id_hex, generation) {
                            eprintln!(
                                "miref-keeper: local blob {}/{} size mismatch ({actual} != {expected}) before r2 upload",
                                &keep_hex[..8],
                                &id_hex[..8]
                            );
                            record_upload_failure(&state, &state_cv, keep_hex, id_hex, retry_base, retry_max);
                        }
                        tokio::task::yield_now().await;
                        continue;
                    }
                    PrepUpload::IoErr(e) => {
                        eprintln!("miref-keeper: reading blob for r2 upload failed: {e:#}");
                        record_upload_failure(&state, &state_cv, keep_hex, id_hex, retry_base, retry_max);
                        tokio::task::yield_now().await;
                        continue;
                    }
                };

                let put_res = tokio::select! {
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                        continue;
                    }
                    r = s3.put_object_file(&s3_key, file, len, &sha256_hex, &md5_bytes) => r,
                };
                if let Err(e) = put_res {
                    eprintln!("miref-keeper: r2 upload failed: {e:#}");
                    record_upload_failure(&state, &state_cv, keep_hex, id_hex, retry_base, retry_max);
                    tokio::task::yield_now().await;
                    continue;
                }

                // Confirm object durability in bucket with HEAD (size + ETag/MD5) before
                // marking this generation eligible for local eviction.
                let head_res = tokio::select! {
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                        continue;
                    }
                    r = s3.head_object(&s3_key) => r,
                };
                let expected_md5_hex = encode_hex(&md5_bytes);
                let confirmed_etag = match head_res.and_then(|meta| verify_head_confirmation(meta, len, &expected_md5_hex)) {
                    Ok(etag) => etag,
                    Err(e) => {
                        eprintln!("miref-keeper: r2 upload confirmation failed: {e:#}");
                        record_upload_failure(&state, &state_cv, keep_hex, id_hex, retry_base, retry_max);
                        tokio::task::yield_now().await;
                        continue;
                    }
                };

                {
                    let mut st = state.lock().expect("r2 state mutex poisoned");
                    st.upload_retries.remove(&(keep_hex.clone(), id_hex.clone()));
                    let entry_present = st
                        .manifest
                        .boards
                        .get(&keep_hex)
                        .and_then(|b| b.get(&id_hex))
                        .is_some();
                    if entry_present {
                        st.mark_dirty();
                        let ver = st.manifest_version;
                        if let Some(entry) = st
                            .manifest
                            .boards
                            .get_mut(&keep_hex)
                            .and_then(|b| b.get_mut(&id_hex))
                        {
                            entry.uploaded_hash = Some(hash_hex.clone());
                            // Only confirm the current generation; if replaced while this upload
                            // was in flight, the newer generation stays pending and non-evictable.
                            if entry.generation == generation && entry.hash == hash_hex {
                                entry.uploaded_generation = Some(generation);
                                entry.uploaded_etag = Some(confirmed_etag);
                                entry.uploaded_at_version = ver;
                            }
                        }
                    } else {
                        // Removed while the upload was in flight: clean up the remote copy.
                        if !st.manifest.pending_deletes.contains(&s3_key) {
                            st.manifest.pending_deletes.push(s3_key);
                            st.mark_dirty();
                        }
                    }
                    state_cv.notify_all();
                }
                tokio::task::yield_now().await;
            }
            NextWork::WaitUntil(deadline) => {
                let wait = deadline.saturating_duration_since(Instant::now());
                tokio::select! {
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    _ = wake_notify.notified() => {}
                    _ = flush_tick.tick() => {
                        flush_and_evict_async(&root, &disk, cache_max_bytes, &state, &state_cv, &flush_lock).await;
                        last_flush = Instant::now();
                    }
                    _ = tokio::time::sleep(wait) => {}
                }
            }
            NextWork::Idle => {
                tokio::select! {
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    _ = wake_notify.notified() => {}
                    _ = flush_tick.tick() => {
                        flush_and_evict_async(&root, &disk, cache_max_bytes, &state, &state_cv, &flush_lock).await;
                        last_flush = Instant::now();
                    }
                }
            }
        }
    }

    pump.abort();
    let _ = flush_manifest_inner(&root, &state, &state_cv, &flush_lock);
}

#[derive(Debug, PartialEq, Eq)]
enum NextWork {
    Delete(String),
    Upload {
        keep_hex: String,
        id_hex: String,
        hash_hex: String,
        generation: u64,
        size: u64,
    },
    WaitUntil(Instant),
    Idle,
}

fn pick_next_work(state: &Mutex<R2State>, now: Instant, max_upload_retries: u32) -> NextWork {
    let st = state.lock().expect("r2 state mutex poisoned");
    let mut earliest: Option<Instant> = None;

    for key in &st.manifest.pending_deletes {
        match st.delete_retries.get(key) {
            Some(info) if info.attempts >= max_upload_retries => continue,
            Some(info) if info.next_attempt > now => {
                earliest = Some(earliest.map_or(info.next_attempt, |e| e.min(info.next_attempt)));
            }
            _ => return NextWork::Delete(key.clone()),
        }
    }

    let mut ready_uploads: Vec<(u64, String, String, String, u64, u64)> = Vec::new();
    for (keep_hex, board) in &st.manifest.boards {
        for (id_hex, entry) in board {
            if !entry.on_disk || entry.is_uploaded() {
                continue;
            }
            let retry_key = (keep_hex.clone(), id_hex.clone());
            if st.committing.contains(&retry_key) {
                continue;
            }
            if let Some(info) = st.upload_retries.get(&retry_key) {
                if info.attempts >= max_upload_retries {
                    continue;
                }
                if info.next_attempt > now {
                    earliest = Some(earliest.map_or(info.next_attempt, |e| e.min(info.next_attempt)));
                    continue;
                }
            }
            ready_uploads.push((
                entry.last_used,
                keep_hex.clone(),
                id_hex.clone(),
                entry.hash.clone(),
                entry.generation,
                entry.size,
            ));
        }
    }
    if let Some((_, keep_hex, id_hex, hash_hex, generation, size)) =
        ready_uploads.into_iter().min_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
        })
    {
        return NextWork::Upload { keep_hex, id_hex, hash_hex, generation, size };
    }

    match earliest {
        Some(t) => NextWork::WaitUntil(t),
        None => NextWork::Idle,
    }
}

fn record_upload_failure(
    state: &Mutex<R2State>,
    state_cv: &Condvar,
    keep_hex: String,
    id_hex: String,
    retry_base: Duration,
    retry_max: Duration,
) {
    let mut st = state.lock().expect("r2 state mutex poisoned");
    st.failed_upload_attempts = st.failed_upload_attempts.saturating_add(1);
    let info = st.upload_retries.entry((keep_hex, id_hex)).or_insert(RetryInfo {
        attempts: 0,
        next_attempt: Instant::now(),
    });
    info.attempts = info.attempts.saturating_add(1);
    info.next_attempt = Instant::now() + backoff_delay(retry_base, retry_max, info.attempts);
    state_cv.notify_all();
}

fn backoff_delay(base: Duration, max: Duration, attempts: u32) -> Duration {
    let shift = attempts.saturating_sub(1).min(20);
    let factor = 1u32 << shift;
    base.saturating_mul(factor).min(max)
}

impl BlobBackend for R2BlobBackend {
    fn has(&self, keep: &[u8; 16], id: &[u8; 16]) -> Result<bool> {
        let keep_hex = encode_hex(keep);
        let id_hex = encode_hex(id);
        let st = self.state.lock().expect("r2 state mutex poisoned");
        Ok(st.manifest.boards.get(&keep_hex).is_some_and(|b| b.contains_key(&id_hex)))
    }

    fn size(&self, keep: &[u8; 16], id: &[u8; 16]) -> Result<Option<u64>> {
        let keep_hex = encode_hex(keep);
        let id_hex = encode_hex(id);
        let st = self.state.lock().expect("r2 state mutex poisoned");
        Ok(st
            .manifest
            .boards
            .get(&keep_hex)
            .and_then(|b| b.get(&id_hex))
            .map(|e| e.size))
    }

    fn hash(&self, keep: &[u8; 16], id: &[u8; 16]) -> Result<Option<[u8; 32]>> {
        let keep_hex = encode_hex(keep);
        let id_hex = encode_hex(id);
        let st = self.state.lock().expect("r2 state mutex poisoned");
        match st.manifest.boards.get(&keep_hex).and_then(|b| b.get(&id_hex)) {
            Some(e) => Ok(Some(decode_hex_exact::<32>(&e.hash)?)),
            None => Ok(None),
        }
    }

    fn open_read(&self, keep: &[u8; 16], id: &[u8; 16], offset: u64) -> Result<Option<Box<dyn Read + Send>>> {
        let keep_hex = encode_hex(keep);
        let id_hex = encode_hex(id);

        let (expected_hash_hex, expected_size, expected_generation, is_uploaded) = {
            let mut st = self.state.lock().expect("r2 state mutex poisoned");
            let Some((hash, size, generation, uploaded)) = st
                .manifest
                .boards
                .get(&keep_hex)
                .and_then(|b| b.get(&id_hex))
                .map(|e| (e.hash.clone(), e.size, e.generation, e.is_uploaded()))
            else {
                return Ok(None);
            };
            let clock = st.touch_clock();
            if let Some(e) = st.manifest.boards.get_mut(&keep_hex).and_then(|b| b.get_mut(&id_hex)) {
                e.last_used = clock;
            }
            (hash, size, generation, uploaded)
        };

        ensure!(offset <= expected_size, "read offset {offset} past blob size {expected_size}");

        let local_path = self.disk.blob_path(keep, id);
        match File::open(&local_path) {
            Ok(mut f) => {
                let len = f.metadata()?.len();
                ensure!(offset <= len, "read offset {offset} past blob size {len}");
                f.seek(SeekFrom::Start(offset))?;
                return Ok(Some(Box::new(f)));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }

        ensure!(
            is_uploaded,
            "blob {}/{} missing from disk before R2 upload completed",
            &keep_hex[..8],
            &id_hex[..8]
        );
        let expected_hash = decode_hex_exact::<32>(&expected_hash_hex)?;
        let s3_key = object_key_hex(&self.prefix, &keep_hex, &id_hex);

        // Cache miss: return a lazy reader so the R2 GET, hash check, and fsynced install
        // happen on the first `read()` outside the global keeper mutex.
        Ok(Some(Box::new(LazyR2Reader {
            disk: Arc::clone(&self.disk),
            state: Arc::clone(&self.state),
            state_cv: Arc::clone(&self.state_cv),
            cmd_tx: self.cmd_tx.clone(),
            fetch_seq: Arc::clone(&self.fetch_seq),
            cache_max_bytes: self.cache_max_bytes,
            keep: *keep,
            id: *id,
            keep_hex,
            id_hex,
            s3_key,
            expected_hash_hex,
            expected_hash,
            expected_size,
            expected_generation,
            offset,
            file: None,
        })))
    }

    fn open_write(&self, keep: &[u8; 16], id: &[u8; 16], hash: &[u8; 32], offset: u64) -> Result<Box<dyn Write + Send>> {
        self.disk.open_write(keep, id, hash, offset)
    }

    fn finish(&self, keep: &[u8; 16], id: &[u8; 16], hash: &[u8; 32]) -> Result<u64> {
        let keep_hex = encode_hex(keep);
        let id_hex = encode_hex(id);
        let hash_hex = encode_hex(hash);
        let s3_key = object_key_hex(&self.prefix, &keep_hex, &id_hex);

        // Mark committing BEFORE disk.finish renames the new file into `blob_path`, so
        // concurrent eviction cannot delete the freshly replaced file before manifest update.
        let mut guard = CommitGuard::enter(Arc::clone(&self.state), keep_hex.clone(), id_hex.clone());
        let file_len = self.disk.finish(keep, id, hash)?;

        {
            let mut st = self.state.lock().expect("r2 state mutex poisoned");
            let clock = st.touch_clock();
            let (prev_gen, prev_uploaded_hash, prev_uploaded_gen, prev_uploaded_etag, prev_uploaded_ver) =
                match st.manifest.boards.get(&keep_hex).and_then(|b| b.get(&id_hex)) {
                    Some(e) => (
                        e.generation,
                        e.uploaded_hash.clone(),
                        e.uploaded_generation,
                        e.uploaded_etag.clone(),
                        e.uploaded_at_version,
                    ),
                    None => (0, None, None, None, 0),
                };
            let new_gen = prev_gen.saturating_add(1);
            st.manifest.boards.entry(keep_hex.clone()).or_default().insert(
                id_hex.clone(),
                R2BlobEntry {
                    hash: hash_hex,
                    size: file_len,
                    generation: new_gen,
                    uploaded_hash: prev_uploaded_hash,
                    uploaded_generation: prev_uploaded_gen,
                    uploaded_etag: prev_uploaded_etag,
                    last_used: clock,
                    on_disk: true,
                    uploaded_at_version: prev_uploaded_ver,
                },
            );
            st.manifest.pending_deletes.retain(|k| k != &s3_key);
            st.upload_retries.remove(&(keep_hex.clone(), id_hex.clone()));
            st.committing.remove(&(keep_hex.clone(), id_hex.clone()));
            guard.disarm();
            st.mark_dirty();
            // Evict other already-confirmed, already-flushed blobs if over budget; never evicts
            // this new generation because `uploaded_generation != Some(new_gen)`.
            evict_to_budget_locked(&mut st, &self.disk, self.cache_max_bytes, Some((&keep_hex, &id_hex)));
            self.state_cv.notify_all();
        }
        let _ = self.cmd_tx.send(WorkerCmd::Wake);
        Ok(file_len)
    }

    fn remove(&self, keep: &[u8; 16], id: &[u8; 16]) -> Result<bool> {
        let keep_hex = encode_hex(keep);
        let id_hex = encode_hex(id);
        let s3_key = object_key_hex(&self.prefix, &keep_hex, &id_hex);

        let mut guard = CommitGuard::enter(Arc::clone(&self.state), keep_hex.clone(), id_hex.clone());
        let disk_removed = self.disk.remove(keep, id)?;

        let manifest_removed = {
            let mut st = self.state.lock().expect("r2 state mutex poisoned");
            let removed_entry = st
                .manifest
                .boards
                .get_mut(&keep_hex)
                .and_then(|b| b.remove(&id_hex));
            st.upload_retries.remove(&(keep_hex.clone(), id_hex.clone()));
            st.committing.remove(&(keep_hex.clone(), id_hex.clone()));
            guard.disarm();
            if let Some(entry) = removed_entry {
                if entry.uploaded_hash.is_some() && !st.manifest.pending_deletes.contains(&s3_key) {
                    st.manifest.pending_deletes.push(s3_key);
                }
                if st.manifest.boards.get(&keep_hex).is_some_and(HashMap::is_empty) {
                    st.manifest.boards.remove(&keep_hex);
                }
                st.mark_dirty();
                self.state_cv.notify_all();
                true
            } else {
                false
            }
        };
        if manifest_removed {
            let _ = self.cmd_tx.send(WorkerCmd::Wake);
        }
        Ok(disk_removed || manifest_removed)
    }

    fn list(&self, keep: &[u8; 16]) -> Result<Vec<([u8; 16], [u8; 8])>> {
        let keep_hex = encode_hex(keep);
        let st = self.state.lock().expect("r2 state mutex poisoned");
        let Some(board) = st.manifest.boards.get(&keep_hex) else {
            return Ok(Vec::new());
        };
        let mut out = Vec::with_capacity(board.len());
        for (id_hex, entry) in board {
            let id = decode_hex_exact::<16>(id_hex)?;
            let full_hash = decode_hex_exact::<32>(&entry.hash)?;
            let mut prefix = [0u8; 8];
            prefix.copy_from_slice(&full_hash[..8]);
            out.push((id, prefix));
        }
        out.sort_unstable_by_key(|(id, _)| *id);
        Ok(out)
    }

    fn prepare_part(&self, keep: &[u8; 16], id: &[u8; 16], hash: &[u8; 32], total: u64) -> Result<u64> {
        self.disk.prepare_part(keep, id, hash, total)
    }

    fn part_size(&self, keep: &[u8; 16], id: &[u8; 16], hash: &[u8; 32]) -> Result<Option<u64>> {
        self.disk.part_size(keep, id, hash)
    }

    fn abort_part(&self, keep: &[u8; 16], id: &[u8; 16], hash: &[u8; 32]) -> Result<()> {
        self.disk.abort_part(keep, id, hash)
    }

    fn remove_all(&self, keep: &[u8; 16]) -> Result<()> {
        let keep_hex = encode_hex(keep);
        // Remove board from manifest first so the worker does not pick files we are deleting.
        let enqueued = {
            let mut st = self.state.lock().expect("r2 state mutex poisoned");
            st.upload_retries.retain(|(k, _), _| k != &keep_hex);
            if let Some(board) = st.manifest.boards.remove(&keep_hex) {
                let mut any = false;
                for (id_hex, entry) in board {
                    if entry.uploaded_hash.is_some() {
                        let key = object_key_hex(&self.prefix, &keep_hex, &id_hex);
                        if !st.manifest.pending_deletes.contains(&key) {
                            st.manifest.pending_deletes.push(key);
                            any = true;
                        }
                    }
                }
                st.mark_dirty();
                self.state_cv.notify_all();
                any
            } else {
                false
            }
        };
        self.disk.remove_all(keep)?;
        if enqueued {
            let _ = self.cmd_tx.send(WorkerCmd::Wake);
        }
        Ok(())
    }

    fn total_bytes(&self, keep: &[u8; 16]) -> Result<u64> {
        let keep_hex = encode_hex(keep);
        let committed = {
            let st = self.state.lock().expect("r2 state mutex poisoned");
            st.manifest
                .boards
                .get(&keep_hex)
                .map(|b| b.values().fold(0u64, |acc, e| acc.saturating_add(e.size)))
                .unwrap_or(0)
        };
        let parts = self.disk.part_bytes(keep)?;
        Ok(committed.saturating_add(parts))
    }

    fn part_count(&self, keep: &[u8; 16]) -> Result<usize> {
        self.disk.part_count(keep)
    }

    fn purge_stale_parts(&self, keep: &[u8; 16], older_than_ms: u64) -> Result<usize> {
        self.disk.purge_stale_parts(keep, older_than_ms)
    }

    fn prepare_finish(&self, keep: &[u8; 16], id: &[u8; 16], hash: &[u8; 32]) -> Result<()> {
        self.disk.prepare_finish(keep, id, hash)
    }

    fn replaces_today(&self, keep: &[u8; 16], id: &[u8; 16], now_ms: u64) -> Result<u32> {
        self.disk.replaces_today(keep, id, now_ms)
    }

    fn record_replace(&self, keep: &[u8; 16], id: &[u8; 16], now_ms: u64) -> Result<u32> {
        self.disk.record_replace(keep, id, now_ms)
    }

    fn flush(&self) -> Result<()> {
        let _ = self.flush_manifest()?;
        Ok(())
    }

    fn tier_stats(&self) -> Option<BlobTierStats> {
        let st = self.state.lock().expect("r2 state mutex poisoned");
        Some(st.tier_stats())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Keeper;
    use crate::limits::Limits;
    use crate::metrics::Metrics;
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    use tempfile::tempdir;
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// In-memory S3-compatible local HTTP server for tests (PUT/GET/HEAD/DELETE + SigV4 + Content-MD5 + ETag).
    struct MockS3 {
        addr: std::net::SocketAddr,
        state: Arc<MockS3State>,
        shutdown_tx: watch::Sender<bool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    #[derive(Default)]
    struct MockS3State {
        objects: Mutex<HashMap<String, Vec<u8>>>,
        fail_next_puts: Mutex<usize>,
        fail_all_puts: AtomicBool,
        corrupt_head_etag: AtomicBool,
        corrupt_head_len: AtomicBool,
        stall_puts: AtomicBool,
        stall_gets: AtomicBool,
        stall_notify: Arc<tokio::sync::Notify>,
        put_started: Arc<tokio::sync::Notify>,
        get_started: Arc<tokio::sync::Notify>,
        put_calls: AtomicUsize,
        get_calls: AtomicUsize,
        head_calls: AtomicUsize,
        delete_calls: AtomicUsize,
        expected_access_key: Mutex<String>,
        expected_secret_key: Mutex<String>,
        expected_region: Mutex<String>,
    }

    impl MockS3 {
        fn start(access_key: &str, secret_key: &str, region: &str) -> Self {
            let state = Arc::new(MockS3State {
                expected_access_key: Mutex::new(access_key.to_owned()),
                expected_secret_key: Mutex::new(secret_key.to_owned()),
                expected_region: Mutex::new(region.to_owned()),
                ..MockS3State::default()
            });
            let (addr_tx, addr_rx) = std::sync::mpsc::sync_channel(1);
            let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
            let st = Arc::clone(&state);

            let thread = std::thread::spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("mock s3 runtime");
                rt.block_on(async move {
                    let listener = TcpListener::bind("127.0.0.1:0")
                        .await
                        .expect("bind mock S3 on 127.0.0.1");
                    let addr = listener.local_addr().expect("local_addr");
                    let _ = addr_tx.send(addr);

                    loop {
                        tokio::select! {
                            changed = shutdown_rx.changed() => {
                                if changed.is_err() || *shutdown_rx.borrow() {
                                    break;
                                }
                            }
                            accepted = listener.accept() => {
                                let Ok((stream, _)) = accepted else { break };
                                let st = Arc::clone(&st);
                                tokio::spawn(async move {
                                    let _ = handle_mock_http(stream, st).await;
                                });
                            }
                        }
                    }
                });
            });

            let addr = addr_rx.recv().expect("mock S3 failed to bind");
            Self { addr, state, shutdown_tx, thread: Some(thread) }
        }

        fn endpoint(&self) -> String {
            format!("http://{}", self.addr)
        }

        fn object(&self, path: &str) -> Option<Vec<u8>> {
            self.state.objects.lock().unwrap().get(path).cloned()
        }
    }

    impl Drop for MockS3 {
        fn drop(&mut self) {
            self.state.stall_puts.store(false, Ordering::SeqCst);
            self.state.stall_gets.store(false, Ordering::SeqCst);
            self.state.stall_notify.notify_waiters();
            let _ = self.shutdown_tx.send(true);
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }

    async fn handle_mock_http<S: AsyncRead + AsyncWrite + Unpin>(
        mut stream: S,
        state: Arc<MockS3State>,
    ) -> Result<()> {
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        let header_end = loop {
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
            let n = stream.read(&mut tmp).await?;
            if n == 0 {
                return Ok(());
            }
            buf.extend_from_slice(&tmp[..n]);
            ensure!(buf.len() <= 64 * 1024, "headers too large");
        };

        let header_str = std::str::from_utf8(&buf[..header_end - 4])?;
        let mut lines = header_str.split("\r\n");
        let req_line = lines.next().context("missing request line")?;
        let mut parts = req_line.split_whitespace();
        let method = parts.next().context("missing method")?.to_owned();
        let path = parts.next().context("missing path")?.to_owned();

        let mut headers = HashMap::new();
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
            }
        }

        if headers
            .get("expect")
            .is_some_and(|v| v.eq_ignore_ascii_case("100-continue"))
        {
            stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").await?;
        }

        let mut body = buf[header_end..].to_vec();
        if let Some(cl) = headers.get("content-length").and_then(|v| v.parse::<usize>().ok()) {
            while body.len() < cl {
                let n = stream.read(&mut tmp).await?;
                if n == 0 {
                    break;
                }
                body.extend_from_slice(&tmp[..n]);
            }
            body.truncate(cl);
        } else if headers
            .get("transfer-encoding")
            .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"))
        {
            body = read_chunked_body(&mut stream, body).await?;
        }

        // Verify SigV4 headers are present and signature matches the configured credentials.
        if !verify_mock_sigv4(&method, &path, &headers, &body, &state) {
            write_http_resp(&mut stream, 403, "Forbidden", &[], false).await?;
            return Ok(());
        }

        match method.as_str() {
            "PUT" => {
                state.put_calls.fetch_add(1, Ordering::SeqCst);
                state.put_started.notify_waiters();
                if state.stall_puts.load(Ordering::SeqCst) {
                    state.stall_notify.notified().await;
                    return Ok(());
                }
                if let Some(hdr_md5) = headers.get("content-md5") {
                    let expected = base64::engine::general_purpose::STANDARD.encode(md5_digest(&body));
                    if hdr_md5 != &expected {
                        write_http_resp(&mut stream, 400, "Bad Request", b"BadDigest", false).await?;
                        return Ok(());
                    }
                }
                let fail_all = state.fail_all_puts.load(Ordering::SeqCst);
                let fail_next = {
                    let mut n = state.fail_next_puts.lock().unwrap();
                    if *n > 0 {
                        *n -= 1;
                        true
                    } else {
                        false
                    }
                };
                if fail_all || fail_next {
                    write_http_resp(&mut stream, 503, "Service Unavailable", b"busy", false).await?;
                    return Ok(());
                }
                let etag = encode_hex(&md5_digest(&body));
                state.objects.lock().unwrap().insert(path, body);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nETag: \"{etag}\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                stream.write_all(resp.as_bytes()).await?;
            }
            "GET" => {
                state.get_calls.fetch_add(1, Ordering::SeqCst);
                state.get_started.notify_waiters();
                if state.stall_gets.load(Ordering::SeqCst) {
                    state.stall_notify.notified().await;
                }
                let obj = state.objects.lock().unwrap().get(&path).cloned();
                match obj {
                    Some(data) => write_http_resp(&mut stream, 200, "OK", &data, false).await?,
                    None => write_http_resp(&mut stream, 404, "Not Found", &[], false).await?,
                }
            }
            "HEAD" => {
                state.head_calls.fetch_add(1, Ordering::SeqCst);
                let obj = state.objects.lock().unwrap().get(&path).cloned();
                match obj {
                    Some(data) => {
                        let n = if state.corrupt_head_len.load(Ordering::SeqCst) {
                            data.len().saturating_add(1)
                        } else {
                            data.len()
                        };
                        let etag = if state.corrupt_head_etag.load(Ordering::SeqCst) {
                            "00000000000000000000000000000000".to_owned()
                        } else {
                            encode_hex(&md5_digest(&data))
                        };
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {n}\r\nETag: \"{etag}\"\r\nConnection: close\r\n\r\n"
                        );
                        stream.write_all(resp.as_bytes()).await?;
                    }
                    None => write_http_resp(&mut stream, 404, "Not Found", &[], true).await?,
                }
            }
            "DELETE" => {
                state.delete_calls.fetch_add(1, Ordering::SeqCst);
                state.objects.lock().unwrap().remove(&path);
                write_http_resp(&mut stream, 204, "No Content", &[], false).await?;
            }
            _ => {
                write_http_resp(&mut stream, 405, "Method Not Allowed", &[], false).await?;
            }
        }
        Ok(())
    }

    fn verify_mock_sigv4(
        method: &str,
        path: &str,
        headers: &HashMap<String, String>,
        body: &[u8],
        state: &MockS3State,
    ) -> bool {
        let Some(auth) = headers.get("authorization") else {
            return false;
        };
        let Some(amz_date) = headers.get("x-amz-date") else {
            return false;
        };
        let Some(payload_hash) = headers.get("x-amz-content-sha256") else {
            return false;
        };
        let Some(host) = headers.get("host") else {
            return false;
        };
        if sha256_hex(body) != *payload_hash {
            return false;
        }
        if amz_date.len() != 16 || !amz_date.ends_with('Z') || &amz_date[8..9] != "T" {
            return false;
        }
        let date_stamp = &amz_date[..8];
        let region = state.expected_region.lock().unwrap().clone();
        let access_key = state.expected_access_key.lock().unwrap().clone();
        let secret_key = state.expected_secret_key.lock().unwrap().clone();

        let content_md5 = headers.get("content-md5").map(String::as_str);
        let (signed_headers, canonical_headers) = match content_md5 {
            Some(md5) if auth.contains("SignedHeaders=content-md5;") => (
                "content-md5;host;x-amz-content-sha256;x-amz-date",
                format!(
                    "content-md5:{md5}\nhost:{host}\nx-amz-content-sha256:{payload_hash}\nx-amz-date:{amz_date}\n"
                ),
            ),
            _ => (
                "host;x-amz-content-sha256;x-amz-date",
                format!("host:{host}\nx-amz-content-sha256:{payload_hash}\nx-amz-date:{amz_date}\n"),
            ),
        };
        let canonical_request = format!(
            "{method}\n{path}\n\n{canonical_headers}\n{signed_headers}\n{payload_hash}"
        );
        let canonical_req_hash = sha256_hex(canonical_request.as_bytes());
        let scope = format!("{date_stamp}/{region}/s3/aws4_request");
        let string_to_sign = format!("AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{canonical_req_hash}");

        let mut k_secret = Vec::with_capacity(4 + secret_key.len());
        k_secret.extend_from_slice(b"AWS4");
        k_secret.extend_from_slice(secret_key.as_bytes());
        let k_date = hmac_sha256(&k_secret, date_stamp.as_bytes());
        let k_region = hmac_sha256(&k_date, region.as_bytes());
        let k_service = hmac_sha256(&k_region, b"s3");
        let k_signing = hmac_sha256(&k_service, b"aws4_request");
        let expected_sig = encode_hex(&hmac_sha256(&k_signing, string_to_sign.as_bytes()));
        let expected_auth = format!(
            "AWS4-HMAC-SHA256 Credential={access_key}/{scope}, SignedHeaders={signed_headers}, Signature={expected_sig}"
        );
        auth == &expected_auth
    }

    async fn read_chunked_body<S: AsyncRead + Unpin>(
        stream: &mut S,
        mut buf: Vec<u8>,
    ) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        let mut tmp = [0u8; 4096];
        loop {
            let line_end = loop {
                if let Some(pos) = buf.windows(2).position(|w| w == b"\r\n") {
                    break pos;
                }
                let n = stream.read(&mut tmp).await?;
                ensure!(n > 0, "unexpected EOF in chunk size");
                buf.extend_from_slice(&tmp[..n]);
            };
            let size_str = std::str::from_utf8(&buf[..line_end])?.split(';').next().unwrap_or("");
            let chunk_len = usize::from_str_radix(size_str.trim(), 16)?;
            buf.drain(..line_end + 2);
            if chunk_len == 0 {
                break;
            }
            while buf.len() < chunk_len + 2 {
                let n = stream.read(&mut tmp).await?;
                ensure!(n > 0, "unexpected EOF in chunk body");
                buf.extend_from_slice(&tmp[..n]);
            }
            out.extend_from_slice(&buf[..chunk_len]);
            buf.drain(..chunk_len + 2);
        }
        Ok(out)
    }

    async fn write_http_resp<S: AsyncWrite + Unpin>(
        stream: &mut S,
        status: u16,
        reason: &str,
        body: &[u8],
        head_only: bool,
    ) -> Result<()> {
        let hdr = format!(
            "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(hdr.as_bytes()).await?;
        if !head_only && !body.is_empty() {
            stream.write_all(body).await?;
        }
        Ok(())
    }

    fn write_secret(dir: &Path, secret: &str) -> PathBuf {
        let p = dir.join("r2.secret");
        fs::write(&p, format!("{secret}\n")).unwrap();
        p
    }

    fn test_config(endpoint: String, secret_file: PathBuf, cache_max_bytes: u64) -> R2Config {
        R2Config {
            endpoint,
            bucket: "miref-test".into(),
            access_key_id: "AKIA_TEST_KEY".into(),
            secret_key_file: secret_file,
            region: "auto".into(),
            prefix: String::new(),
            cache_max_bytes,
            retry_base_ms: 20,
            retry_max_ms: 80,
            max_upload_retries: 10,
            manifest_flush_ms: 30,
        }
    }

    fn put_blob(backend: &dyn BlobBackend, keep: &[u8; 16], id: &[u8; 16], data: &[u8]) -> [u8; 32] {
        let hash = *blake3::hash(data).as_bytes();
        let off = backend.prepare_part(keep, id, &hash, data.len() as u64).unwrap();
        {
            let mut w = backend.open_write(keep, id, &hash, off).unwrap();
            w.write_all(data).unwrap();
        }
        backend.finish(keep, id, &hash).unwrap();
        hash
    }

    fn wait_state(
        backend: &R2BlobBackend,
        timeout: Duration,
        mut pred: impl FnMut(&R2State) -> bool,
    ) -> bool {
        let deadline = Instant::now() + timeout;
        let mut guard = backend.state.lock().unwrap();
        while !pred(&guard) {
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            let (g, res) = backend.state_cv.wait_timeout(guard, rem).unwrap();
            guard = g;
            if res.timed_out() && !pred(&guard) {
                return false;
            }
        }
        true
    }

    #[test]
    fn sigv4_matches_aws_and_rfc4231_vectors() {
        // RFC 4231 Test Case 2 (Jefe / what do ya want for nothing?)
        assert_eq!(
            encode_hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );

        assert_eq!(format_amz_time(0), ("19700101".into(), "19700101T000000Z".into()));
        // 2013-05-24T00:00:00Z = 1369353600 (official AWS S3 SigV4 example timestamp)
        assert_eq!(
            format_amz_time(1_369_353_600),
            ("20130524".into(), "20130524T000000Z".into())
        );
        // Leap day: 2024-02-29T12:34:56Z = 1709210096
        assert_eq!(
            format_amz_time(1_709_210_096),
            ("20240229".into(), "20240229T123456Z".into())
        );

        // Verify SigV4 deterministic output for AWS S3 PUT-style canonical inputs.
        let sig = sign_v4(
            "PUT",
            "examplebucket.s3.amazonaws.com",
            "/test$file.text",
            "",
            &sha256_hex(b"Welcome to Amazon S3."),
            "us-east-1",
            "AKIAIOSFODNN7EXAMPLE",
            "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            1_369_353_600,
        );
        assert_eq!(sig.amz_date, "20130524T000000Z");
        assert!(sig.authorization.starts_with(
            "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, SignedHeaders=host;x-amz-content-sha256;x-amz-date, Signature="
        ));
        assert_eq!(
            sig.authorization.rsplit("Signature=").next().unwrap().len(),
            64
        );
    }

    #[test]
    fn md5_matches_rfc1321_vectors() {
        let vectors: &[(&[u8], &str)] = &[
            (b"", "d41d8cd98f00b204e9800998ecf8427e"),
            (b"a", "0cc175b9c0f1b6a831c399e269772661"),
            (b"abc", "900150983cd24fb0d6963f7d28e17f72"),
            (b"message digest", "f96b697d7cb7938d525a2f31aaf161d0"),
            (b"abcdefghijklmnopqrstuvwxyz", "c3fcd3d76192e4007dfb496cca67e13b"),
            (
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789",
                "d174ab98d277d9f5a5611c2c9f419d9f",
            ),
        ];
        for (input, expected) in vectors {
            assert_eq!(encode_hex(&md5_digest(input)), *expected);
        }
        // Streaming byte-by-byte across block boundaries matches one-shot.
        let long: Vec<u8> = (0u8..=200).collect();
        let mut h = Md5::new();
        for chunk in long.chunks(7) {
            h.update(chunk);
        }
        assert_eq!(h.finalize(), md5_digest(&long));
    }

    #[test]
    fn parse_endpoint_lowercases_host_and_short_str_handles_utf8() {
        let p = parse_endpoint("HTTPS://My-Acct.R2.CloudflareStorage.COM:443/Prefix/").unwrap();
        assert_eq!(p.host, "my-acct.r2.cloudflarestorage.com");
        assert_eq!(p.base_path, "/Prefix");
        assert_eq!(p.base_url, "https://my-acct.r2.cloudflarestorage.com:443/Prefix");

        let p2 = parse_endpoint("http://Example.LOCAL:80").unwrap();
        assert_eq!(p2.host, "example.local");

        // Multi-byte UTF-8 access key must never panic in Debug.
        assert_eq!(short_str("🔑🔐🗝️abcdef"), "🔑🔐🗝\u{fe0f}ab...");
        assert_eq!(short_str("éé"), "éé...");
    }

    #[test]
    fn config_load_validates_and_hides_secret() {
        let dir = tempdir().unwrap();
        let secret_val = "super-secret-r2-token-value";
        let secret_file = write_secret(dir.path(), secret_val);
        let cfg_path = dir.path().join("r2.json");
        fs::write(
            &cfg_path,
            serde_json::json!({
                "endpoint": "https://acct.r2.cloudflarestorage.com/",
                "bucket": "miref-blobs",
                "access_key_id": "🔑AKIA12345678",
                "secret_key_file": secret_file,
            })
            .to_string(),
        )
        .unwrap();

        let cfg = R2Config::load_file(&cfg_path).unwrap();
        assert_eq!(cfg.region, "auto");
        assert_eq!(cfg.cache_max_bytes, DEFAULT_CACHE_MAX_BYTES);
        assert_eq!(cfg.load_secret().unwrap(), secret_val);
        let dbg = format!("{cfg:?}");
        assert!(!dbg.contains(secret_val), "Debug must never contain the secret");

        // Reject missing secret file and bad endpoint scheme.
        let bad_path = dir.path().join("bad.json");
        fs::write(
            &bad_path,
            serde_json::json!({
                "endpoint": "ftp://example.com",
                "bucket": "b",
                "access_key_id": "k",
                "secret_key_file": secret_file,
            })
            .to_string(),
        )
        .unwrap();
        assert!(R2Config::load_file(&bad_path).is_err());
    }

    // R8 #1: eviction never deletes an entry while committing or whose current generation is unconfirmed.
    #[test]
    fn eviction_skips_committing_and_unconfirmed_generation() {
        let dir = tempdir().unwrap();
        let disk = DiskBlobBackend::new(dir.path());
        let keep = [0x51; 16];
        let id = [0x61; 16];
        let keep_hex = encode_hex(&keep);
        let id_hex = encode_hex(&id);

        let h1 = put_blob(&disk, &keep, &id, &[1u8; 64]);
        let h1_hex = encode_hex(&h1);
        let manifest = load_and_reconcile_manifest(dir.path(), &disk, "").unwrap();
        let mut st = R2State::new(manifest, 5);

        // Confirm gen 1 and mark flushed.
        {
            let e = st.manifest.boards.get_mut(&keep_hex).unwrap().get_mut(&id_hex).unwrap();
            e.uploaded_hash = Some(h1_hex.clone());
            e.uploaded_generation = Some(e.generation);
            e.uploaded_etag = Some(encode_hex(&md5_digest(&[1u8; 64])));
            e.uploaded_at_version = 0;
        }

        // While committing (simulating `disk.finish` replace in progress), eviction must skip it.
        st.committing.insert((keep_hex.clone(), id_hex.clone()));
        evict_to_budget_locked(&mut st, &disk, 0, None);
        assert!(disk.blob_path(&keep, &id).exists(), "committing blob must not be evicted");
        assert!(st.manifest.boards[&keep_hex][&id_hex].on_disk);
        st.committing.remove(&(keep_hex.clone(), id_hex.clone()));

        // Replace with gen 2: uploaded_generation is still Some(1), so eviction must skip gen 2.
        let h2 = put_blob(&disk, &keep, &id, &[2u8; 64]);
        {
            let e = st.manifest.boards.get_mut(&keep_hex).unwrap().get_mut(&id_hex).unwrap();
            e.hash = encode_hex(&h2);
            e.generation += 1;
            e.on_disk = true;
        }
        evict_to_budget_locked(&mut st, &disk, 0, None);
        assert!(disk.blob_path(&keep, &id).exists(), "unconfirmed generation must not be evicted");

        // Confirm gen 2 in memory, but NOT yet flushed: still not evictable!
        st.mark_dirty();
        let ver = st.manifest_version;
        {
            let e = st.manifest.boards.get_mut(&keep_hex).unwrap().get_mut(&id_hex).unwrap();
            e.uploaded_hash = Some(encode_hex(&h2));
            e.uploaded_generation = Some(e.generation);
            e.uploaded_etag = Some(encode_hex(&md5_digest(&[2u8; 64])));
            e.uploaded_at_version = ver;
        }
        evict_to_budget_locked(&mut st, &disk, 0, None);
        assert!(
            disk.blob_path(&keep, &id).exists(),
            "confirmed blob must not be evicted before manifest flush"
        );

        // Once flushed, eviction deletes it cleanly.
        st.flushed_version = ver;
        evict_to_budget_locked(&mut st, &disk, 0, None);
        assert!(!disk.blob_path(&keep, &id).exists());
        assert!(!st.manifest.boards[&keep_hex][&id_hex].on_disk);
    }

    // R8 #2: missing or bit-rotted local blobs never spin the worker; retries are bounded with backoff.
    #[test]
    fn worker_handles_missing_and_corrupted_local_blob_without_spinning() {
        let dir = tempdir().unwrap();
        let disk = DiskBlobBackend::new(dir.path());
        let keep = [0x52; 16];
        let id_missing = [0x01; 16];
        let id_corrupt = [0x02; 16];
        let keep_hex = encode_hex(&keep);
        let id_missing_hex = encode_hex(&id_missing);
        let id_corrupt_hex = encode_hex(&id_corrupt);

        let h_missing = put_blob(&disk, &keep, &id_missing, b"vanishing-blob");
        let h_corrupt = put_blob(&disk, &keep, &id_corrupt, b"bitrot-blob-data");
        let manifest = load_and_reconcile_manifest(dir.path(), &disk, "").unwrap();
        let state = Mutex::new(R2State::new(manifest, 3));
        let cv = Condvar::new();

        // Delete id_missing externally: prepare_upload_file returns NotFound and worker drops it.
        fs::remove_file(disk.blob_path(&keep, &id_missing)).unwrap();
        assert!(matches!(
            prepare_upload_file(&disk.blob_path(&keep, &id_missing), &h_missing, 14),
            PrepUpload::NotFound
        ));
        handle_missing_upload_file(&state, &cv, &keep_hex, &id_missing_hex, 1);
        assert!(!state.lock().unwrap().manifest.boards[&keep_hex].contains_key(&id_missing_hex));

        // Corrupt id_corrupt on disk (same size, wrong bytes): prepare_upload_file sees HashMismatch.
        fs::write(disk.blob_path(&keep, &id_corrupt), b"CORRUPT-DATA-XXX").unwrap();
        assert!(matches!(
            prepare_upload_file(&disk.blob_path(&keep, &id_corrupt), &h_corrupt, 16),
            PrepUpload::HashMismatch
        ));

        // Recording failures applies backoff and stops retrying after max_upload_retries (3).
        let base = Duration::from_secs(10);
        let max = Duration::from_secs(60);
        for attempt in 1..=3 {
            record_upload_failure(&state, &cv, keep_hex.clone(), id_corrupt_hex.clone(), base, max);
            if attempt < 3 {
                assert!(matches!(
                    pick_next_work(&state, Instant::now(), 3),
                    NextWork::WaitUntil(_)
                ));
            }
        }
        assert_eq!(state.lock().unwrap().failed_upload_attempts, 3);
        assert_eq!(state.lock().unwrap().exhausted_upload_count(), 1);
        assert_eq!(pick_next_work(&state, Instant::now() + Duration::from_secs(3600), 3), NextWork::Idle);
        // Never evicted despite exhausted retries.
        assert!(disk.blob_path(&keep, &id_corrupt).exists());
    }

    // R8 #3: open_read on a cache miss returns a lazy reader immediately without network I/O.
    #[test]
    fn open_read_on_cache_miss_returns_lazy_reader_without_blocking() {
        let dir = tempdir().unwrap();
        let secret_file = write_secret(dir.path(), "test-secret");
        let keep = [0x53; 16];
        let id = [0x73; 16];
        let data = b"evicted-blob-bytes";
        let hash = *blake3::hash(data).as_bytes();

        // Pre-seed r2_state.json with an uploaded, evicted blob (not on disk).
        fs::create_dir_all(dir.path().join("boards").join(encode_hex(&keep))).unwrap();
        let mut manifest = R2Manifest::default();
        manifest.boards.entry(encode_hex(&keep)).or_default().insert(
            encode_hex(&id),
            R2BlobEntry {
                hash: encode_hex(&hash),
                size: data.len() as u64,
                generation: 1,
                uploaded_hash: Some(encode_hex(&hash)),
                uploaded_generation: Some(1),
                uploaded_etag: Some(encode_hex(&md5_digest(data))),
                last_used: 1,
                on_disk: false,
                uploaded_at_version: 0,
            },
        );
        save_manifest(dir.path(), &manifest).unwrap();

        let cfg = test_config("http://127.0.0.1:1".into(), secret_file, 1024);
        let backend = R2BlobBackend::open(dir.path(), cfg).unwrap();

        // open_read returns immediately (no HTTP call while caller holds keeper lock).
        let t0 = Instant::now();
        let mut reader = backend.open_read(&keep, &id, 0).unwrap().expect("lazy reader");
        assert!(t0.elapsed() < Duration::from_secs(1));
        assert!(!backend.is_on_disk(&keep, &id));

        // Shut down worker so read() fails fast rather than waiting on a socket; proves fetch
        // only happens inside read(), not inside open_read().
        backend.shutdown();
        let mut buf = Vec::new();
        assert!(reader.read_to_end(&mut buf).is_err());
    }

    // R8 #4: corrupt r2_state.json refuses to start with a clear error and saves a .bak copy.
    #[test]
    fn corrupt_state_file_refuses_start_and_saves_bak() {
        let dir = tempdir().unwrap();
        let secret_file = write_secret(dir.path(), "test-secret");
        let state_file = state_path(dir.path());
        let corrupt = b"{not valid json!!!";
        fs::write(&state_file, corrupt).unwrap();

        let cfg = test_config("http://127.0.0.1:1".into(), secret_file.clone(), 1024);
        let err = R2BlobBackend::open(dir.path(), cfg).err().expect("must refuse corrupt state");
        let msg = format!("{err:#}");
        assert!(msg.contains("corrupt R2 state file"), "unexpected error: {msg}");
        assert!(msg.contains(".bak"), "error should mention .bak backup: {msg}");

        let bak = corrupt_backup_path(&state_file);
        assert_eq!(fs::read(&bak).unwrap(), corrupt);
        // Original corrupt file remains in place so a restart does not silently reset to empty.
        assert_eq!(fs::read(&state_file).unwrap(), corrupt);
        let cfg2 = test_config("http://127.0.0.1:1".into(), secret_file, 1024);
        assert!(R2BlobBackend::open(dir.path(), cfg2).is_err());
    }

    // R8 #5: manifest writes are batched behind a dirty flag and only fsynced on flush.
    #[test]
    fn manifest_writes_are_batched_until_flush() {
        let dir = tempdir().unwrap();
        let secret_file = write_secret(dir.path(), "test-secret");
        let mut cfg = test_config("http://127.0.0.1:1".into(), secret_file, 1024 * 1024);
        cfg.manifest_flush_ms = 60_000; // long interval so we control flush explicitly
        cfg.retry_base_ms = 60_000;
        let backend = R2BlobBackend::open(dir.path(), cfg).unwrap();

        let keep = [0x55; 16];
        for i in 1u8..=3 {
            put_blob(&backend, &keep, &[i; 16], &[i; 32]);
        }

        {
            let st = backend.state.lock().unwrap();
            assert!(st.dirty, "manifest must be marked dirty after finishes");
            assert_eq!(st.manifest_flushes, 0, "finish must not fsync manifest synchronously");
        }
        assert!(!state_path(dir.path()).exists(), "r2_state.json not written until flush");

        assert!(backend.flush_manifest().unwrap());
        {
            let st = backend.state.lock().unwrap();
            assert!(!st.dirty);
            assert_eq!(st.manifest_flushes, 1);
        }
        assert!(state_path(dir.path()).exists());
        // Second flush when clean is a no-op.
        assert!(!backend.flush_manifest().unwrap());
        assert_eq!(backend.state.lock().unwrap().manifest_flushes, 1);

        let on_disk: R2Manifest = serde_json::from_slice(&fs::read(state_path(dir.path())).unwrap()).unwrap();
        assert_eq!(on_disk.boards[&encode_hex(&keep)].len(), 3);

        backend.shutdown();
    }

    // R8 #6: HEAD confirmation requires matching Content-Length and strong ETag == MD5.
    #[test]
    fn head_confirmation_requires_matching_size_and_etag() {
        let md5_hex = encode_hex(&md5_digest(b"hello world"));
        let ok_meta = HeadMeta {
            content_length: Some(11),
            etag: Some(format!("\"{md5_hex}\"")),
        };
        assert_eq!(verify_head_confirmation(Some(ok_meta), 11, &md5_hex).unwrap(), md5_hex);

        // 404, missing length, wrong length, missing etag, weak etag, and wrong etag all fail.
        assert!(verify_head_confirmation(None, 11, &md5_hex).is_err());
        assert!(verify_head_confirmation(
            Some(HeadMeta { content_length: None, etag: Some(format!("\"{md5_hex}\"")) }),
            11,
            &md5_hex
        )
        .is_err());
        assert!(verify_head_confirmation(
            Some(HeadMeta { content_length: Some(10), etag: Some(format!("\"{md5_hex}\"")) }),
            11,
            &md5_hex
        )
        .is_err());
        assert!(verify_head_confirmation(
            Some(HeadMeta { content_length: Some(11), etag: None }),
            11,
            &md5_hex
        )
        .is_err());
        assert!(verify_head_confirmation(
            Some(HeadMeta { content_length: Some(11), etag: Some(format!("W/\"{md5_hex}\"")) }),
            11,
            &md5_hex
        )
        .is_err());
        assert!(verify_head_confirmation(
            Some(HeadMeta {
                content_length: Some(11),
                etag: Some("\"00000000000000000000000000000000\"".into()),
            }),
            11,
            &md5_hex
        )
        .is_err());
    }

    // R8 #7 (low): leftover `.fetch-*.tmp` files are removed on startup; metrics expose R2 counters.
    #[test]
    fn open_cleans_fetch_tmps_and_metrics_export_r2_stats() {
        let dir = tempdir().unwrap();
        let disk = DiskBlobBackend::new(dir.path());
        let keep = [0x57; 16];
        let id = [0x09; 16];
        put_blob(&disk, &keep, &id, b"real-blob");
        let stale_tmp = disk.blobs_dir(&keep).join(".fetch-deadbeef-1.tmp");
        fs::write(&stale_tmp, b"partial-crash").unwrap();

        let secret_file = write_secret(dir.path(), "test-secret");
        let mut cfg = test_config("http://127.0.0.1:1".into(), secret_file, 1024 * 1024);
        cfg.retry_base_ms = 60_000;
        let backend = Arc::new(R2BlobBackend::open(dir.path(), cfg).unwrap());
        assert!(!stale_tmp.exists(), "leftover .fetch-* temp file must be cleaned on open");
        assert!(disk.blob_path(&keep, &id).exists());

        // Stop worker before setting deterministic counters so no in-flight retry races the assert.
        backend.shutdown();
        backend.state.lock().unwrap().failed_upload_attempts = 4;
        let keeper = Keeper::with_backend(
            dir.path(),
            [7u8; 32],
            Limits::default(),
            Arc::clone(&backend) as Arc<dyn BlobBackend>,
            1_795_000_000_000,
        )
        .unwrap();
        let metrics = Metrics::new(Arc::new(Mutex::new(keeper)));
        let text = metrics.render(1_795_000_000_000);
        assert!(text.contains("miref_keeper_r2_pending_uploads 1\n"));
        assert!(text.contains("miref_keeper_r2_failed_upload_attempts_total 4\n"));
        assert!(text.contains("miref_keeper_r2_exhausted_uploads 0\n"));
        assert!(text.contains("miref_keeper_r2_local_cache_bytes 9\n"));
    }

    // R8 #8: trimmed duplex check — unsigned requests to the mock S3 are refused with 403.
    #[test]
    fn mock_s3_rejects_unsigned_request_over_duplex() {
        let state = Arc::new(MockS3State {
            expected_access_key: Mutex::new("AKIA_TEST".into()),
            expected_secret_key: Mutex::new("secret-val".into()),
            expected_region: Mutex::new("auto".into()),
            ..MockS3State::default()
        });
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let (mut client, server) = tokio::io::duplex(64 * 1024);
            let srv = tokio::spawn(handle_mock_http(server, state));
            client
                .write_all(b"GET /b/k HTTP/1.1\r\nHost: 127.0.0.1:9000\r\n\r\n")
                .await
                .unwrap();
            client.shutdown().await.unwrap();
            let mut resp = Vec::new();
            client.read_to_end(&mut resp).await.unwrap();
            srv.await.unwrap().unwrap();
            assert!(resp.starts_with(b"HTTP/1.1 403 "));
        });
    }

    #[test]
    fn reconcile_and_eviction_preserve_unuploaded_and_discover_existing() {
        let dir = tempdir().unwrap();
        let disk = DiskBlobBackend::new(dir.path());
        let keep = [0x44; 16];
        let id_old = [0x01; 16];
        let id_new = [0x02; 16];

        // Pre-existing blobs on disk before R2 was turned on.
        let h_old = put_blob(&disk, &keep, &id_old, &[1u8; 60]);
        let h_new = put_blob(&disk, &keep, &id_new, &[2u8; 60]);

        let manifest = load_and_reconcile_manifest(dir.path(), &disk, "").unwrap();
        let mut st = R2State::new(manifest, 10);
        assert_eq!(st.pending_upload_count(), 2);
        assert_eq!(st.local_cache_bytes(), 120);

        // Even with cache_max_bytes = 0, un-uploaded blobs are never evicted.
        evict_to_budget_locked(&mut st, &disk, 0, None);
        assert_eq!(st.local_cache_bytes(), 120);
        assert!(disk.blob_path(&keep, &id_old).exists());
        assert!(disk.blob_path(&keep, &id_new).exists());

        // Mark only id_old as HEAD-confirmed & flushed: now eviction drops id_old and keeps id_new.
        let keep_hex = encode_hex(&keep);
        {
            let e = st
                .manifest
                .boards
                .get_mut(&keep_hex)
                .unwrap()
                .get_mut(&encode_hex(&id_old))
                .unwrap();
            e.uploaded_hash = Some(encode_hex(&h_old));
            e.uploaded_generation = Some(e.generation);
            e.uploaded_etag = Some(encode_hex(&md5_digest(&[1u8; 60])));
            e.uploaded_at_version = 0;
        }
        save_manifest(dir.path(), &st.manifest).unwrap();
        evict_to_budget_locked(&mut st, &disk, 60, None);
        assert!(!disk.blob_path(&keep, &id_old).exists());
        assert!(disk.blob_path(&keep, &id_new).exists());
        assert_eq!(st.local_cache_bytes(), 60);

        // Reconciling after a restart preserves evicted id_old and keeps id_new pending upload.
        let m2 = load_and_reconcile_manifest(dir.path(), &disk, "").unwrap();
        let b = m2.boards.get(&keep_hex).unwrap();
        let e_old = b.get(&encode_hex(&id_old)).unwrap();
        let e_new = b.get(&encode_hex(&id_new)).unwrap();
        assert!(e_old.is_uploaded() && !e_old.on_disk);
        assert!(!e_new.is_uploaded() && e_new.on_disk && e_new.hash == encode_hex(&h_new));
    }

    // --- Loopback HTTP tests against MockS3 (run outside the sandbox) ---

    #[test]
    fn s3_client_put_head_get_delete() {
        let dir = tempdir().unwrap();
        let mock = MockS3::start("AKIA_TEST_KEY", "test-secret-key", "auto");
        let secret_file = write_secret(dir.path(), "test-secret-key");
        let cfg = test_config(mock.endpoint(), secret_file, 1024);
        let client = S3Client::from_config(&cfg).unwrap();

        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let key = "boards/11/blobs/22";
            assert_eq!(client.head_object(key).await.unwrap(), None);
            assert_eq!(client.get_object(key).await.unwrap(), None);

            let payload = b"ciphertext-payload";
            let expected_etag = format!("\"{}\"", encode_hex(&md5_digest(payload)));
            client.put_object(key, payload.to_vec()).await.unwrap();
            assert_eq!(
                client.head_object(key).await.unwrap(),
                Some(HeadMeta {
                    content_length: Some(18),
                    etag: Some(expected_etag),
                })
            );
            assert_eq!(client.get_object(key).await.unwrap().as_deref(), Some(&payload[..]));

            client.delete_object(key).await.unwrap();
            assert_eq!(client.head_object(key).await.unwrap(), None);
            // Deleting a missing key is idempotent.
            client.delete_object(key).await.unwrap();
        });

        assert_eq!(mock.state.put_calls.load(Ordering::SeqCst), 1);
        assert_eq!(mock.state.head_calls.load(Ordering::SeqCst), 3);
        assert_eq!(mock.state.get_calls.load(Ordering::SeqCst), 2);
        assert_eq!(mock.state.delete_calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn upload_evict_and_download_same_bytes() {
        let dir = tempdir().unwrap();
        let mock = MockS3::start("AKIA_TEST_KEY", "test-secret-key", "auto");
        let secret_file = write_secret(dir.path(), "test-secret-key");
        // Cache fits 1 blob (64 bytes) but not 2 (128 bytes).
        let cfg = test_config(mock.endpoint(), secret_file, 80);
        let backend = R2BlobBackend::open(dir.path(), cfg).unwrap();

        let keep = [0x11; 16];
        let id_a = [0xaa; 16];
        let id_b = [0xbb; 16];
        let data_a: Vec<u8> = (0u8..64).collect();
        let data_b: Vec<u8> = (100u8..164).collect();

        let hash_a = put_blob(&backend, &keep, &id_a, &data_a);
        assert!(wait_state(&backend, Duration::from_secs(5), |st| {
            st.pending_upload_count() == 0 && !st.dirty
        }));
        assert_eq!(
            mock.object(&format!("/miref-test/boards/{}/blobs/{}", encode_hex(&keep), encode_hex(&id_a)))
                .as_deref(),
            Some(data_a.as_slice())
        );
        assert!(backend.is_uploaded(&keep, &id_a));
        assert!(backend.is_on_disk(&keep, &id_a));
        assert!(mock.state.head_calls.load(Ordering::SeqCst) >= 1);

        // Second blob exceeds 80-byte local cache: A is evicted once uploaded and flushed.
        let hash_b = put_blob(&backend, &keep, &id_b, &data_b);
        assert!(wait_state(&backend, Duration::from_secs(5), |st| {
            st.pending_upload_count() == 0 && st.local_cache_bytes() <= 80
        }));

        assert!(!backend.is_on_disk(&keep, &id_a), "oldest uploaded blob should be evicted");
        assert!(!backend.disk.blob_path(&keep, &id_a).exists());
        assert!(backend.is_on_disk(&keep, &id_b));

        // Metadata still reflects both blobs.
        assert!(backend.has(&keep, &id_a).unwrap());
        assert_eq!(backend.size(&keep, &id_a).unwrap(), Some(64));
        assert_eq!(backend.hash(&keep, &id_a).unwrap(), Some(hash_a));
        assert_eq!(backend.total_bytes(&keep).unwrap(), 128);
        assert_eq!(backend.list(&keep).unwrap().len(), 2);

        // Cache miss on A fetches from R2 lazily and returns the exact same bytes (including at offset).
        let mut got = Vec::new();
        backend.open_read(&keep, &id_a, 0).unwrap().unwrap().read_to_end(&mut got).unwrap();
        assert_eq!(got, data_a);
        assert!(mock.state.get_calls.load(Ordering::SeqCst) >= 1);

        let mut tail = Vec::new();
        backend.open_read(&keep, &id_a, 20).unwrap().unwrap().read_to_end(&mut tail).unwrap();
        assert_eq!(tail, data_a[20..]);

        // Removing B deletes its remote copy too.
        assert_eq!(backend.hash(&keep, &id_b).unwrap(), Some(hash_b));
        assert!(backend.remove(&keep, &id_b).unwrap());
        assert!(wait_state(&backend, Duration::from_secs(5), |st| {
            st.manifest.pending_deletes.is_empty()
        }));
        assert!(mock
            .object(&format!("/miref-test/boards/{}/blobs/{}", encode_hex(&keep), encode_hex(&id_b)))
            .is_none());

        backend.shutdown();
    }

    #[test]
    fn failed_copy_is_retried_and_not_evicted_before_success() {
        let dir = tempdir().unwrap();
        let mock = MockS3::start("AKIA_TEST_KEY", "test-secret-key", "auto");
        mock.state.fail_all_puts.store(true, Ordering::SeqCst);
        let secret_file = write_secret(dir.path(), "test-secret-key");
        let cfg = test_config(mock.endpoint(), secret_file, 0);
        let backend = R2BlobBackend::open(dir.path(), cfg).unwrap();

        let keep = [0x22; 16];
        let id = [0xcc; 16];
        let data = b"must survive failed uploads until copied to r2";
        put_blob(&backend, &keep, &id, data);

        // Wait for at least 2 failed PUT attempts and prove the file was NOT evicted.
        assert!(wait_state(&backend, Duration::from_secs(5), |st| {
            st.failed_upload_attempts >= 2
        }));
        assert!(!backend.is_uploaded(&keep, &id));
        assert!(backend.is_on_disk(&keep, &id), "un-uploaded blob must not be evicted");
        assert!(backend.disk.blob_path(&keep, &id).exists());

        // Re-enable PUTs: background retry succeeds, HEAD confirms, flushes, and evicts local copy.
        mock.state.fail_all_puts.store(false, Ordering::SeqCst);
        assert!(wait_state(&backend, Duration::from_secs(5), |st| {
            st.pending_upload_count() == 0 && st.local_cache_bytes() == 0
        }));
        assert!(mock.state.put_calls.load(Ordering::SeqCst) >= 3);
        assert!(backend.is_uploaded(&keep, &id));
        assert!(!backend.is_on_disk(&keep, &id));
        assert!(!backend.disk.blob_path(&keep, &id).exists());

        // Fetch back from R2 and verify exact bytes.
        let mut fetched = Vec::new();
        backend.open_read(&keep, &id, 0).unwrap().unwrap().read_to_end(&mut fetched).unwrap();
        assert_eq!(fetched, data);

        backend.shutdown();
    }

    // R8 #6 + #8: PUT 200 with bad HEAD ETag is NOT confirmed or evicted; tampered bucket GET is refused.
    #[test]
    fn head_mismatch_blocks_eviction_and_tampered_fetch_is_refused() {
        let dir = tempdir().unwrap();
        let mock = MockS3::start("AKIA_TEST_KEY", "test-secret-key", "auto");
        mock.state.corrupt_head_etag.store(true, Ordering::SeqCst);
        let secret_file = write_secret(dir.path(), "test-secret-key");
        let cfg = test_config(mock.endpoint(), secret_file, 0);
        let backend = R2BlobBackend::open(dir.path(), cfg).unwrap();

        let keep = [0x66; 16];
        let id = [0x77; 16];
        let data = b"verified-by-head-and-blake3";
        put_blob(&backend, &keep, &id, data);

        assert!(wait_state(&backend, Duration::from_secs(5), |st| {
            st.failed_upload_attempts >= 2
        }));
        assert!(!backend.is_uploaded(&keep, &id));
        assert!(backend.is_on_disk(&keep, &id), "must not evict when HEAD ETag mismatches");

        // Restore honest HEAD: upload confirms and evicts.
        mock.state.corrupt_head_etag.store(false, Ordering::SeqCst);
        assert!(wait_state(&backend, Duration::from_secs(5), |st| {
            st.pending_upload_count() == 0 && st.local_cache_bytes() == 0
        }));
        assert!(!backend.is_on_disk(&keep, &id));

        // Tamper with the bucket object (same length, flipped byte): fetch MUST be refused.
        let s3_path = format!("/miref-test/boards/{}/blobs/{}", encode_hex(&keep), encode_hex(&id));
        {
            let mut objs = mock.state.objects.lock().unwrap();
            let obj = objs.get_mut(&s3_path).unwrap();
            obj[0] ^= 0xff;
        }
        let mut reader = backend.open_read(&keep, &id, 0).unwrap().unwrap();
        let mut out = Vec::new();
        assert!(reader.read_to_end(&mut out).is_err(), "tampered R2 object must be rejected");
        assert!(!backend.is_on_disk(&keep, &id), "tampered object must not be installed");
        assert!(!backend.disk.blob_path(&keep, &id).exists());

        backend.shutdown();
    }

    // R8 #1 + #8: replacing a blob over budget preserves the new version until it is uploaded.
    #[test]
    fn replace_over_budget_preserves_new_blob_until_uploaded() {
        let dir = tempdir().unwrap();
        let mock = MockS3::start("AKIA_TEST_KEY", "test-secret-key", "auto");
        let secret_file = write_secret(dir.path(), "test-secret-key");
        let cfg = test_config(mock.endpoint(), secret_file, 0);
        let backend = R2BlobBackend::open(dir.path(), cfg).unwrap();

        let keep = [0x88; 16];
        let id_a = [0x01; 16];
        let id_b = [0x02; 16];
        put_blob(&backend, &keep, &id_a, b"version-one-data");
        assert!(wait_state(&backend, Duration::from_secs(5), |st| {
            st.pending_upload_count() == 0 && st.local_cache_bytes() == 0
        }));

        // Block PUTs, replace id_a with v2 and also write id_b: v2 must stay on disk.
        mock.state.fail_all_puts.store(true, Ordering::SeqCst);
        let v2 = b"version-two-replacement";
        put_blob(&backend, &keep, &id_a, v2);
        put_blob(&backend, &keep, &id_b, b"other-blob");
        assert!(wait_state(&backend, Duration::from_secs(5), |st| {
            st.failed_upload_attempts >= 1
        }));
        assert!(!backend.is_uploaded(&keep, &id_a));
        assert!(backend.is_on_disk(&keep, &id_a));

        // Re-enable PUTs: v2 uploads, confirms, evicts, and reads back v2 (never v1).
        mock.state.fail_all_puts.store(false, Ordering::SeqCst);
        assert!(wait_state(&backend, Duration::from_secs(5), |st| {
            st.pending_upload_count() == 0 && st.local_cache_bytes() == 0
        }));
        let mut got = Vec::new();
        backend.open_read(&keep, &id_a, 0).unwrap().unwrap().read_to_end(&mut got).unwrap();
        assert_eq!(got, v2);

        backend.shutdown();
    }

    // R8 #7 (low): shutdown aborts an in-flight stalled PUT promptly instead of waiting 300s.
    #[test]
    fn shutdown_aborts_stalled_put_promptly() {
        let dir = tempdir().unwrap();
        let mock = MockS3::start("AKIA_TEST_KEY", "test-secret-key", "auto");
        mock.state.stall_puts.store(true, Ordering::SeqCst);
        let secret_file = write_secret(dir.path(), "test-secret-key");
        let cfg = test_config(mock.endpoint(), secret_file, 1024);
        let backend = R2BlobBackend::open(dir.path(), cfg).unwrap();

        put_blob(&backend, &[0x99; 16], &[0x01; 16], b"stalled-upload-bytes");
        // Wait until the mock server has accepted the PUT request.
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            while mock.state.put_calls.load(Ordering::SeqCst) == 0 {
                let _ = tokio::time::timeout(Duration::from_millis(50), mock.state.put_started.notified()).await;
            }
        });

        let t0 = Instant::now();
        backend.shutdown();
        assert!(
            t0.elapsed() < Duration::from_secs(3),
            "shutdown should abort in-flight PUT promptly, took {:?}",
            t0.elapsed()
        );
    }

    // R8 #3: cache-miss fetch from R2 executes outside the global Keeper mutex.
    #[test]
    fn cache_miss_fetch_runs_outside_keeper_mutex() {
        let dir = tempdir().unwrap();
        let mock = MockS3::start("AKIA_TEST_KEY", "test-secret-key", "auto");
        let secret_file = write_secret(dir.path(), "test-secret-key");
        let cfg = test_config(mock.endpoint(), secret_file, 0);
        let backend = Arc::new(R2BlobBackend::open(dir.path(), cfg).unwrap());

        let keep = [0x9a; 16];
        let id = [0x1b; 16];
        let payload = b"slow-r2-download-payload";
        put_blob(backend.as_ref(), &keep, &id, payload);
        assert!(wait_state(&backend, Duration::from_secs(5), |st| {
            st.pending_upload_count() == 0 && st.local_cache_bytes() == 0
        }));
        assert!(!backend.is_on_disk(&keep, &id));

        let keeper = Arc::new(Mutex::new(
            Keeper::with_backend(
                dir.path(),
                [8u8; 32],
                Limits::default(),
                Arc::clone(&backend) as Arc<dyn BlobBackend>,
                1_795_000_000_000,
            )
            .unwrap(),
        ));

        // Pause GET on mock S3; opening the reader under Keeper lock returns immediately.
        mock.state.stall_gets.store(true, Ordering::SeqCst);
        let mut reader = {
            let k = keeper.lock().unwrap();
            k.blob_backend().open_read(&keep, &id, 0).unwrap().unwrap()
        };

        let read_thread = std::thread::spawn(move || {
            let mut out = Vec::new();
            reader.read_to_end(&mut out).unwrap();
            out
        });

        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            while mock.state.get_calls.load(Ordering::SeqCst) == 0 {
                let _ = tokio::time::timeout(Duration::from_millis(50), mock.state.get_started.notified()).await;
            }
        });

        // While the R2 GET is in flight, the global Keeper lock is completely uncontended.
        assert!(keeper.try_lock().is_ok(), "Keeper mutex must not be held during R2 GET");

        // Release GET and verify the exact bytes are read and cached.
        mock.state.stall_gets.store(false, Ordering::SeqCst);
        mock.state.stall_notify.notify_waiters();
        assert_eq!(read_thread.join().unwrap(), payload);
        assert!(backend.is_on_disk(&keep, &id));

        backend.shutdown();
    }

    #[test]
    fn restart_resumes_pending_copies() {
        let dir = tempdir().unwrap();
        let mock = MockS3::start("AKIA_TEST_KEY", "test-secret-key", "auto");
        mock.state.fail_all_puts.store(true, Ordering::SeqCst);
        let secret_file = write_secret(dir.path(), "test-secret-key");

        let keep = [0x33; 16];
        let id_pending = [0xdd; 16];
        let id_evicted = [0xee; 16];
        let data_pending = b"pending across restart";
        let data_evicted = b"already uploaded and evicted before restart";
        // Ensure board dir exists as `BoardStore::list_keep_ids` looks under `boards/<hex>`.
        fs::create_dir_all(dir.path().join("boards").join(encode_hex(&keep))).unwrap();

        // First upload one blob that succeeds and gets evicted, then block PUTs and write a second.
        mock.state.fail_all_puts.store(false, Ordering::SeqCst);
        {
            let cfg = test_config(mock.endpoint(), secret_file.clone(), 0);
            let b1 = R2BlobBackend::open(dir.path(), cfg).unwrap();

            put_blob(&b1, &keep, &id_evicted, data_evicted);
            assert!(wait_state(&b1, Duration::from_secs(5), |st| {
                st.pending_upload_count() == 0 && st.local_cache_bytes() == 0
            }));
            assert!(!b1.is_on_disk(&keep, &id_evicted));

            // Now break R2 uploads and write the second blob.
            mock.state.fail_all_puts.store(true, Ordering::SeqCst);
            put_blob(&b1, &keep, &id_pending, data_pending);
            assert!(wait_state(&b1, Duration::from_secs(5), |st| {
                st.failed_upload_attempts >= 1
            }));
            assert!(!b1.is_uploaded(&keep, &id_pending));
            assert!(b1.is_on_disk(&keep, &id_pending));
            b1.shutdown();
        }

        // Mock S3 does not have the pending blob yet.
        let pending_s3_path = format!(
            "/miref-test/boards/{}/blobs/{}",
            encode_hex(&keep),
            encode_hex(&id_pending)
        );
        assert!(mock.object(&pending_s3_path).is_none());

        // Allow PUTs again and restart a fresh backend on the same data directory.
        mock.state.fail_all_puts.store(false, Ordering::SeqCst);
        let cfg2 = test_config(mock.endpoint(), secret_file, 0);
        let b2 = R2BlobBackend::open(dir.path(), cfg2).unwrap();

        assert!(wait_state(&b2, Duration::from_secs(5), |st| {
            st.pending_upload_count() == 0 && st.local_cache_bytes() == 0
        }));
        assert_eq!(mock.object(&pending_s3_path).as_deref(), Some(&data_pending[..]));
        assert!(b2.is_uploaded(&keep, &id_pending));

        // Both the resumed blob and the previously evicted blob read back identically.
        let mut out1 = Vec::new();
        b2.open_read(&keep, &id_pending, 0).unwrap().unwrap().read_to_end(&mut out1).unwrap();
        assert_eq!(out1, data_pending);

        let mut out2 = Vec::new();
        b2.open_read(&keep, &id_evicted, 0).unwrap().unwrap().read_to_end(&mut out2).unwrap();
        assert_eq!(out2, data_evicted);

        b2.shutdown();
    }
}
