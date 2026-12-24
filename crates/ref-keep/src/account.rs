//! Account key derivation and encrypted board cards ("my boards on every device").
//!
//! The account key (AK, 32 random bytes) is shared by the devices signed in to one account. The keeper never has
//! it: it stores each card as an opaque ciphertext.
//!
//! Card bytes: `0x01 || salt (24) || ChaCha20-Poly1305(card key, nonce 0, aad, plaintext)`, where the card key is
//! derived from `AK || salt` (a fresh random salt per card, so nonce 0 is used once per key), `aad` is
//! `"miref-card-v1\0" || keep id`, and the plaintext is JSON padded with spaces to a multiple of 1 KiB.

use crate::record::KeeperAddr;
use crate::{codec, keys};
use anyhow::{Context, Result, ensure};
use ed25519_dalek::SigningKey;
use serde::{Deserialize, Serialize};

/// Context for deriving a board's account signing key from `AK || board id`.
pub const CTX_BOARD_KEY: &str = "miref-account board key v1";
/// Context for deriving a card's encryption key from `AK || salt`.
pub const CTX_CARD: &str = "miref-account card v1";

/// Largest sealed card the keeper stores (64 KiB).
pub const MAX_CARD_BYTES: usize = 64 * 1024;
/// Largest total size of the access records in one card (48 KiB), unless the newest one alone is larger.
pub const MAX_CARD_ACCESS_BYTES: usize = 48 * 1024;
/// `Card.v` written and read by this build.
pub const CARD_VERSION: u16 = 1;

const FORMAT: u8 = 0x01;
const SALT_LEN: usize = 24;
const HEADER_LEN: usize = 1 + SALT_LEN;
const PAD: usize = 1024;
const AAD_PREFIX: &[u8; 14] = b"miref-card-v1\0";

/// Capability advertised by keepers that accept account proofs and store cards:
/// `blake3("miref-cap:account-1")[..16]`.
pub fn cap_account() -> [u8; 16] {
    let h = blake3::hash(b"miref-cap:account-1");
    let mut out = [0u8; 16];
    out.copy_from_slice(&h.as_bytes()[..16]);
    out
}

/// What one device of an account tells the others about a board it keeps online.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Card {
    pub v: u16,
    /// Board id.
    pub board: String,
    pub title: String,
    /// Founder of the online copy (with `board` it gives the keep id).
    #[serde(with = "codec::hex32")]
    pub founder: [u8; 32],
    pub keeper: KeeperAddr,
    /// Signed access records as JSON, oldest first, the newest last.
    pub access: Vec<String>,
    pub updated_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub swatches: Vec<String>,
}

/// The account's Ed25519 key for one board.
pub fn board_key(ak: &[u8; 32], board: &str) -> SigningKey {
    let mut input = Vec::with_capacity(32 + board.len());
    input.extend_from_slice(ak);
    input.extend_from_slice(board.as_bytes());
    SigningKey::from_bytes(&blake3::derive_key(CTX_BOARD_KEY, &input))
}

fn card_key(ak: &[u8; 32], salt: &[u8; SALT_LEN]) -> [u8; 32] {
    let mut input = [0u8; 32 + SALT_LEN];
    input[..32].copy_from_slice(ak);
    input[32..].copy_from_slice(salt);
    blake3::derive_key(CTX_CARD, &input)
}

fn card_aad(keep: &[u8; 16]) -> [u8; 30] {
    let mut aad = [0u8; 30];
    aad[..14].copy_from_slice(AAD_PREFIX);
    aad[14..].copy_from_slice(keep);
    aad
}

/// Plaintext JSON padded with spaces (JSON readers skip them).
fn padded_json(card: &Card) -> Vec<u8> {
    let mut json = serde_json::to_vec(card).expect("a card always serializes");
    json.resize(json.len().next_multiple_of(PAD), b' ');
    json
}

/// Encrypt `card` for the devices of the account.
///
/// The oldest access records are left out until the rest fits [`MAX_CARD_ACCESS_BYTES`] and the sealed card fits
/// [`MAX_CARD_BYTES`]; the newest one always stays. When even that is too large the result is over
/// [`MAX_CARD_BYTES`] and the keeper refuses it: check the length before sending.
pub fn seal_card(ak: &[u8; 32], keep: &[u8; 16], card: &Card) -> Vec<u8> {
    let mut card = card.clone();
    let mut total: usize = card.access.iter().map(String::len).sum();
    let mut drop = 0;
    while total > MAX_CARD_ACCESS_BYTES && card.access.len() - drop > 1 {
        total -= card.access[drop].len();
        drop += 1;
    }
    card.access.drain(..drop);
    let mut plain = padded_json(&card);
    // JSON escaping makes the records larger than their own bytes.
    while HEADER_LEN + plain.len() + 16 > MAX_CARD_BYTES && card.access.len() > 1 {
        card.access.remove(0);
        plain = padded_json(&card);
    }

    let salt = keys::random24();
    let ct = keys::aead_seal(&card_key(ak, &salt), &[0u8; 12], &card_aad(keep), &plain);
    let mut out = Vec::with_capacity(HEADER_LEN + ct.len());
    out.push(FORMAT);
    out.extend_from_slice(&salt);
    out.extend_from_slice(&ct);
    out
}

/// Decrypt a card of board `keep`. Fails for another account key, another board, or a newer card format.
pub fn open_card(ak: &[u8; 32], keep: &[u8; 16], bytes: &[u8]) -> Result<Card> {
    ensure!(bytes.len() <= MAX_CARD_BYTES, "card exceeds 64 KiB limit");
    let (header, ct) = bytes.split_at_checked(HEADER_LEN).context("card too short")?;
    ensure!(header[0] == FORMAT, "unsupported card format {}", header[0]);
    let mut salt = [0u8; SALT_LEN];
    salt.copy_from_slice(&header[1..]);
    let plain = keys::aead_open(&card_key(ak, &salt), &[0u8; 12], &card_aad(keep), ct)?;
    let card: Card = serde_json::from_slice(&plain)?;
    ensure!(card.v == CARD_VERSION, "unsupported card version {}", card.v);
    ensure!(!card.access.is_empty(), "card has no access record");
    Ok(card)
}
