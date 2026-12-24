//! Shared formats, key derivation, ciphers, and verification checks for the MiRef board keeper.
//!
//! Pure synchronous library with no I/O, no async, and no dependency on `ref-core`.
//! Builds identically on native targets and `wasm32-unknown-unknown`.

pub mod account;
pub mod blob;
pub mod entry;
pub mod keys;
pub mod record;
pub mod wire;

/// ALPN for the board keeper protocol (`e18keep/1`).
pub const ALPN_KEEP: &[u8] = b"e18keep/1";

/// Protocol version carried in `ToKeeper::Hello` and `FromKeeper::Hello`.
pub const PROTOCOL_VERSION: u16 = 1;

/// Maximum serialized size of a `SignedKeep` record (256 KiB).
pub const MAX_RECORD_BYTES: usize = 256 * 1024;

/// Maximum encrypted payload size of a single update entry (4 MiB).
pub const MAX_ENTRY_BYTES: usize = 4 * 1024 * 1024;

/// Maximum encrypted payload size of a snapshot entry (64 MiB).
pub const MAX_SNAPSHOT_BYTES: usize = 64 * 1024 * 1024;

/// Maximum display name length in an entry payload, in Unicode scalar values.
pub const MAX_PAYLOAD_NAME_CHARS: usize = 40;

/// Capability tag advertised in `e18ref/2` `Hello.tags` for `Ctrl::Keep` support:
/// `blake3("miref-cap:keep-1")[..16]`.
pub fn cap_keep() -> [u8; 16] {
    let h = blake3::hash(b"miref-cap:keep-1");
    let mut out = [0u8; 16];
    out.copy_from_slice(&h.as_bytes()[..16]);
    out
}

/// Capability advertised by keepers that accept and store comments documents.
pub fn cap_keep_comments() -> [u8; 16] {
    let h = blake3::hash(b"miref-cap:keep-comments-1");
    let mut out = [0u8; 16];
    out.copy_from_slice(&h.as_bytes()[..16]);
    out
}

/// Most bytes of an add-device request (`ToKeeper::DeviceAsk`).
pub const MAX_DEVICE_REQ_BYTES: usize = 8 * 1024;
/// Most bytes of an answer to one (`ToKeeper::DeviceAnswer`).
pub const MAX_DEVICE_ANS_BYTES: usize = 4 * 1024;
/// How long an add-device request stays open at the keeper.
pub const DEVICE_ASK_TTL_MS: u64 = 10 * 60 * 1000;

/// Capability of keepers and clients that know the account key register and the add-device relay.
pub fn cap_device_add() -> [u8; 16] {
    let h = blake3::hash(b"miref-cap:device-add-1");
    let mut out = [0u8; 16];
    out.copy_from_slice(&h.as_bytes()[..16]);
    out
}

pub(crate) mod codec {
    use anyhow::{Result, bail, ensure};
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;
    use serde::{Deserialize, Deserializer, Serialize, Serializer, de, ser::SerializeTuple};

    pub fn encode_hex(bytes: &[u8]) -> String {
        let mut s = String::with_capacity(bytes.len() * 2);
        for &b in bytes {
            const HEX: &[u8; 16] = b"0123456789abcdef";
            s.push(HEX[(b >> 4) as usize] as char);
            s.push(HEX[(b & 0x0f) as usize] as char);
        }
        s
    }

    pub fn decode_hex_exact<const N: usize>(s: &str) -> Result<[u8; N]> {
        ensure!(s.len() == N * 2, "expected {} lowercase hex chars, got {}", N * 2, s.len());
        let bytes = s.as_bytes();
        let mut out = [0u8; N];
        for i in 0..N {
            let hi = hex_nibble(bytes[i * 2])?;
            let lo = hex_nibble(bytes[i * 2 + 1])?;
            out[i] = (hi << 4) | lo;
        }
        Ok(out)
    }

    fn hex_nibble(b: u8) -> Result<u8> {
        match b {
            b'0'..=b'9' => Ok(b - b'0'),
            b'a'..=b'f' => Ok(b - b'a' + 10),
            _ => bail!("invalid lowercase hex byte"),
        }
    }

    pub mod hex16 {
        use super::*;
        pub fn serialize<S: Serializer>(v: &[u8; 16], s: S) -> Result<S::Ok, S::Error> {
            s.serialize_str(&encode_hex(v))
        }
        pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[u8; 16], D::Error> {
            let s = String::deserialize(d)?;
            decode_hex_exact(&s).map_err(de::Error::custom)
        }
    }

    pub mod opt_hex16 {
        use super::*;
        pub fn serialize<S: Serializer>(v: &Option<[u8; 16]>, s: S) -> Result<S::Ok, S::Error> {
            match v {
                Some(id) => s.serialize_some(&encode_hex(id)),
                None => s.serialize_none(),
            }
        }
        pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<[u8; 16]>, D::Error> {
            let opt = Option::<String>::deserialize(d)?;
            opt.map(|s| decode_hex_exact(&s).map_err(de::Error::custom)).transpose()
        }
    }

    pub mod hex32 {
        use super::*;
        pub fn serialize<S: Serializer>(v: &[u8; 32], s: S) -> Result<S::Ok, S::Error> {
            s.serialize_str(&encode_hex(v))
        }
        pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[u8; 32], D::Error> {
            let s = String::deserialize(d)?;
            decode_hex_exact(&s).map_err(de::Error::custom)
        }
    }

    pub mod vec_hex32 {
        use super::*;
        pub fn serialize<S: Serializer>(v: &[[u8; 32]], s: S) -> Result<S::Ok, S::Error> {
            use serde::ser::SerializeSeq;
            let mut seq = s.serialize_seq(Some(v.len()))?;
            for item in v {
                seq.serialize_element(&encode_hex(item))?;
            }
            seq.end()
        }
        pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<[u8; 32]>, D::Error> {
            let list = Vec::<String>::deserialize(d)?;
            list.into_iter().map(|s| decode_hex_exact(&s).map_err(de::Error::custom)).collect()
        }
    }

    pub mod b64_80 {
        use super::*;
        pub fn serialize<S: Serializer>(v: &[u8; 80], s: S) -> Result<S::Ok, S::Error> {
            s.serialize_str(&STANDARD.encode(v))
        }
        pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[u8; 80], D::Error> {
            let s = String::deserialize(d)?;
            let raw = STANDARD.decode(&s).map_err(de::Error::custom)?;
            raw.try_into().map_err(|_| de::Error::custom("expected 80 bytes"))
        }
    }

    pub mod b64_vec {
        use super::*;
        pub fn serialize<S: Serializer>(v: &[u8], s: S) -> Result<S::Ok, S::Error> {
            s.serialize_str(&STANDARD.encode(v))
        }
        pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
            let s = String::deserialize(d)?;
            STANDARD.decode(&s).map_err(de::Error::custom)
        }
    }

    /// Encodes `[u8; 64]` as a fixed 64-byte tuple (no length prefix in postcard, matching `[u8; 32]`).
    pub mod bytes64 {
        use super::*;
        use std::fmt;

        pub fn serialize<S: Serializer>(v: &[u8; 64], s: S) -> Result<S::Ok, S::Error> {
            let mut tup = s.serialize_tuple(64)?;
            for b in v {
                tup.serialize_element(b)?;
            }
            tup.end()
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[u8; 64], D::Error> {
            struct Visitor;
            impl<'de> de::Visitor<'de> for Visitor {
                type Value = [u8; 64];
                fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                    f.write_str("64 bytes")
                }
                fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<[u8; 64], A::Error> {
                    let mut out = [0u8; 64];
                    for (i, slot) in out.iter_mut().enumerate() {
                        *slot = seq.next_element()?.ok_or_else(|| de::Error::invalid_length(i, &self))?;
                    }
                    Ok(out)
                }
            }
            d.deserialize_tuple(64, Visitor)
        }
    }

    pub mod vec_head_sig {
        use super::*;
        use serde::ser::SerializeSeq;

        type HeadSig = (Vec<u8>, [u8; 64]);

        #[derive(Serialize)]
        struct Pair<'a>(&'a Vec<u8>, #[serde(with = "bytes64")] [u8; 64]);

        #[derive(Deserialize)]
        struct OwnedPair(Vec<u8>, #[serde(with = "bytes64")] [u8; 64]);

        pub fn serialize<S: Serializer>(v: &[HeadSig], s: S) -> Result<S::Ok, S::Error> {
            let mut seq = s.serialize_seq(Some(v.len()))?;
            for (head, sig) in v {
                seq.serialize_element(&Pair(head, *sig))?;
            }
            seq.end()
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<HeadSig>, D::Error> {
            let pairs = Vec::<OwnedPair>::deserialize(d)?;
            Ok(pairs.into_iter().map(|OwnedPair(h, s)| (h, s)).collect())
        }
    }
}

pub use codec::{decode_hex_exact, encode_hex};

#[cfg(test)]
mod tests;
