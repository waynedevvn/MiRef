//! Deterministic chunked image encryption with Padme length padding (spec §11).
//!
//! Plaintext stream layout before chunking:
//! `u64_be(plain_len) || file_bytes || zero_padding`, total length `padded_len(8 + plain_len)`.
//! Cut into 64 KiB chunks, each sealed with ChaCha20-Poly1305:
//! `nonce = chunk_index (u64 BE) || 0u8, 0u8, 0u8 || is_last (u8)`, `aad = blob_id`.

use crate::keys;
use anyhow::{Result, bail, ensure};

/// Plaintext bytes per full encrypted blob chunk (64 KiB, `KEEP_BLOB_CHUNK`).
pub const BLOB_CHUNK: usize = 64 * 1024;
/// ChaCha20-Poly1305 authentication tag length.
pub const TAG_LEN: usize = 16;
/// Ciphertext bytes per full encrypted blob chunk.
pub const CIPHER_CHUNK: usize = BLOB_CHUNK + TAG_LEN;

/// `blob_id = blake3_keyed(K_id_e, file_hash)[..16]`.
pub fn blob_id(bck: &[u8; 32], file_hash: &[u8; 32]) -> [u8; 16] {
    blob_id_with(&keys::blob_id_key(bck), file_hash)
}

/// [`blob_id`] with `K_id_e = keys::blob_id_key(BCK_e)` already derived, for checking many files under one key.
pub fn blob_id_with(k_id: &[u8; 32], file_hash: &[u8; 32]) -> [u8; 16] {
    let h = blake3::keyed_hash(k_id, file_hash);
    let mut out = [0u8; 16];
    out.copy_from_slice(&h.as_bytes()[..16]);
    out
}

/// `blob_key = derive("miref-keep blob v1", BCK_e || file_hash)`.
pub fn blob_key(bck: &[u8; 32], file_hash: &[u8; 32]) -> [u8; 32] {
    let mut input = [0u8; 64];
    input[..32].copy_from_slice(bck);
    input[32..].copy_from_slice(file_hash);
    blake3::derive_key(keys::CTX_BLOB, &input)
}

/// Padme padded length (Nikitin et al., PURBs Algorithm 1): at most ~12% overhead.
pub fn padded_len(len: u64) -> u64 {
    padded_len_checked(len).unwrap_or(u64::MAX)
}

fn padded_len_checked(len: u64) -> Option<u64> {
    if len <= 1 {
        return Some(len);
    }
    let e = 63 - len.leading_zeros();
    let s = 32 - e.leading_zeros();
    let last_bits = e.saturating_sub(s);
    if last_bits == 0 {
        return Some(len);
    }
    let mask = (1u64 << last_bits) - 1;
    len.checked_add(mask).map(|v| v & !mask)
}

/// Total padded plaintext stream length for a file of `plain_len` bytes: `padded_len(8 + plain_len)`.
pub fn stream_len(plain_len: u64) -> Option<u64> {
    let with_hdr = plain_len.checked_add(8)?;
    padded_len_checked(with_hdr)
}

/// Exact ciphertext length for a file of `plain_len` bytes.
pub fn ciphertext_len(plain_len: u64) -> u64 {
    let s = padded_len(plain_len.saturating_add(8));
    let chunks = s.div_ceil(BLOB_CHUNK as u64);
    s.saturating_add(chunks.saturating_mul(TAG_LEN as u64))
}

/// Ciphertext byte offset of the start of `chunk`.
pub fn chunk_cipher_offset(chunk: u64) -> Option<u64> {
    chunk.checked_mul(CIPHER_CHUNK as u64)
}

/// Plaintext file byte offset corresponding to the start of `chunk`, clamped to `plain_len`.
pub fn chunk_file_offset(chunk: u64, plain_len: u64) -> u64 {
    if chunk == 0 {
        0
    } else {
        chunk.saturating_mul(BLOB_CHUNK as u64).saturating_sub(8).min(plain_len)
    }
}

fn chunk_nonce(chunk_index: u64, is_last: bool) -> [u8; 12] {
    let mut nonce = [0u8; 12];
    nonce[..8].copy_from_slice(&chunk_index.to_be_bytes());
    nonce[11] = u8::from(is_last);
    nonce
}

fn parse_total_ct_len(total_ct_len: u64) -> Result<(u64, u64)> {
    ensure!(total_ct_len >= (8 + TAG_LEN) as u64, "ciphertext too short");
    let full = total_ct_len / CIPHER_CHUNK as u64;
    let rem = total_ct_len % CIPHER_CHUNK as u64;
    let (stream, chunks) = if rem == 0 {
        let stream = full
            .checked_mul(BLOB_CHUNK as u64)
            .ok_or_else(|| anyhow::anyhow!("stream length overflow"))?;
        (stream, full)
    } else {
        ensure!(rem > TAG_LEN as u64, "final ciphertext chunk cannot have 0 plaintext bytes");
        let last_plain = rem - TAG_LEN as u64;
        let stream = full
            .checked_mul(BLOB_CHUNK as u64)
            .and_then(|v| v.checked_add(last_plain))
            .ok_or_else(|| anyhow::anyhow!("stream length overflow"))?;
        let chunks = full.checked_add(1).ok_or_else(|| anyhow::anyhow!("chunk count overflow"))?;
        (stream, chunks)
    };
    ensure!(stream >= 8, "stream too short");
    ensure!(
        padded_len_checked(stream) == Some(stream),
        "stream length does not match Padme padded length"
    );
    Ok((stream, chunks))
}

/// Streaming chunk-by-chunk blob encryptor that can start from any chunk boundary.
pub struct Encryptor {
    key: [u8; 32],
    blob_id: [u8; 16],
    plain_len: u64,
    stream_len: u64,
    num_chunks: u64,
    chunk_idx: u64,
    file_pos: u64,
    buf: Vec<u8>,
}

impl Encryptor {
    /// Start encrypting a file of `plain_len` bytes from chunk 0.
    pub fn new(key: [u8; 32], blob_id: [u8; 16], plain_len: u64) -> Result<Self> {
        Self::from_chunk(key, blob_id, plain_len, 0)
    }

    /// Start encrypting from `start_chunk` (for resumable uploads).
    ///
    /// Feed file bytes starting at [`Self::file_offset()`].
    pub fn from_chunk(key: [u8; 32], blob_id: [u8; 16], plain_len: u64, start_chunk: u64) -> Result<Self> {
        let s = stream_len(plain_len).ok_or_else(|| anyhow::anyhow!("file length overflow"))?;
        let num_chunks = s.div_ceil(BLOB_CHUNK as u64);
        let _total_ct = num_chunks
            .checked_mul(TAG_LEN as u64)
            .and_then(|tags| s.checked_add(tags))
            .ok_or_else(|| anyhow::anyhow!("ciphertext length overflow"))?;
        ensure!(start_chunk <= num_chunks, "start_chunk {start_chunk} exceeds {num_chunks}");
        let file_pos = chunk_file_offset(start_chunk, plain_len);
        let mut buf = Vec::with_capacity(BLOB_CHUNK);
        if start_chunk == 0 {
            buf.extend_from_slice(&plain_len.to_be_bytes());
        }
        Ok(Self {
            key,
            blob_id,
            plain_len,
            stream_len: s,
            num_chunks,
            chunk_idx: start_chunk,
            file_pos,
            buf,
        })
    }

    /// File byte offset from which the caller should feed bytes into [`Self::push`].
    pub fn file_offset(&self) -> u64 {
        self.file_pos
    }

    /// Index of the next ciphertext chunk to be emitted.
    pub fn chunk_index(&self) -> u64 {
        self.chunk_idx
    }

    /// Total number of chunks in the full blob.
    pub fn num_chunks(&self) -> u64 {
        self.num_chunks
    }

    /// Total ciphertext length of the full blob.
    pub fn ciphertext_len(&self) -> u64 {
        self.stream_len + self.num_chunks * TAG_LEN as u64
    }

    /// Push plaintext file bytes (starting from `file_offset()`) and append any completed non-final
    /// ciphertext chunks to `out`.
    pub fn push(&mut self, mut input: &[u8], out: &mut Vec<u8>) -> Result<()> {
        let remaining_file = self.plain_len - self.file_pos;
        ensure!(input.len() as u64 <= remaining_file, "input exceeds declared plain_len");
        while !input.is_empty() {
            let space = BLOB_CHUNK - self.buf.len();
            let take = space.min(input.len());
            self.buf.extend_from_slice(&input[..take]);
            input = &input[take..];
            self.file_pos += take as u64;
            if self.buf.len() == BLOB_CHUNK && self.chunk_idx + 1 < self.num_chunks {
                self.emit_chunk(false, out);
            }
        }
        Ok(())
    }

    /// Finish encryption after all remaining file bytes have been pushed, appending Padme zero
    /// padding and the final ciphertext chunk(s) to `out`.
    pub fn finish(mut self, out: &mut Vec<u8>) -> Result<()> {
        ensure!(self.file_pos == self.plain_len, "missing plaintext bytes before finish");
        while self.chunk_idx < self.num_chunks {
            let target = self.current_chunk_plain_len();
            if self.buf.len() < target {
                self.buf.resize(target, 0);
            }
            let is_last = self.chunk_idx + 1 == self.num_chunks;
            self.emit_chunk(is_last, out);
        }
        Ok(())
    }

    fn current_chunk_plain_len(&self) -> usize {
        if self.chunk_idx + 1 < self.num_chunks {
            BLOB_CHUNK
        } else {
            (self.stream_len - self.chunk_idx * BLOB_CHUNK as u64) as usize
        }
    }

    fn emit_chunk(&mut self, is_last: bool, out: &mut Vec<u8>) {
        let nonce = chunk_nonce(self.chunk_idx, is_last);
        let ct = keys::aead_seal(&self.key, &nonce, &self.blob_id, &self.buf);
        out.extend_from_slice(&ct);
        self.buf.clear();
        self.chunk_idx += 1;
    }
}

/// Streaming chunk-by-chunk blob decryptor that can start from any chunk boundary.
pub struct Decryptor {
    key: [u8; 32],
    blob_id: [u8; 16],
    stream_len: u64,
    num_chunks: u64,
    chunk_idx: u64,
    plain_len: Option<u64>,
    buf: Vec<u8>,
}

impl Decryptor {
    /// Start decrypting a blob of `total_ct_len` ciphertext bytes from chunk 0.
    pub fn new(key: [u8; 32], blob_id: [u8; 16], total_ct_len: u64) -> Result<Self> {
        let (stream_len, num_chunks) = parse_total_ct_len(total_ct_len)?;
        Ok(Self {
            key,
            blob_id,
            stream_len,
            num_chunks,
            chunk_idx: 0,
            plain_len: None,
            buf: Vec::with_capacity(CIPHER_CHUNK),
        })
    }

    /// Start decrypting from `start_chunk` (for resumable downloads).
    ///
    /// Requires `plain_len` (learned from chunk 0) when `start_chunk > 0` so padding can be stripped
    /// and verified on the final chunk(s).
    pub fn from_chunk(
        key: [u8; 32],
        blob_id: [u8; 16],
        total_ct_len: u64,
        start_chunk: u64,
        plain_len: u64,
    ) -> Result<Self> {
        let (actual_stream_len, num_chunks) = parse_total_ct_len(total_ct_len)?;
        ensure!(start_chunk <= num_chunks, "start_chunk {start_chunk} exceeds {num_chunks}");
        ensure!(plain_len <= actual_stream_len - 8, "declared length exceeds stream length");
        ensure!(
            stream_len(plain_len) == Some(actual_stream_len),
            "stream length does not match Padme padded length"
        );
        Ok(Self {
            key,
            blob_id,
            stream_len: actual_stream_len,
            num_chunks,
            chunk_idx: start_chunk,
            plain_len: Some(plain_len),
            buf: Vec::with_capacity(CIPHER_CHUNK),
        })
    }

    /// Declared plaintext file length once chunk 0 has been decrypted (or supplied to `from_chunk`).
    pub fn plain_len(&self) -> Option<u64> {
        self.plain_len
    }

    /// Index of the next ciphertext chunk expected.
    pub fn chunk_index(&self) -> u64 {
        self.chunk_idx
    }

    /// Total number of chunks in the full blob.
    pub fn num_chunks(&self) -> u64 {
        self.num_chunks
    }

    fn current_chunk_ct_len(&self) -> usize {
        if self.chunk_idx + 1 < self.num_chunks {
            CIPHER_CHUNK
        } else {
            ((self.stream_len - self.chunk_idx * BLOB_CHUNK as u64) as usize) + TAG_LEN
        }
    }

    /// Push ciphertext bytes (starting at `chunk_cipher_offset(start_chunk)`) and append decrypted
    /// plaintext file bytes to `out`.
    pub fn push(&mut self, mut input: &[u8], out: &mut Vec<u8>) -> Result<()> {
        while !input.is_empty() {
            if self.chunk_idx >= self.num_chunks {
                bail!("trailing ciphertext bytes after final chunk");
            }
            let need = self.current_chunk_ct_len() - self.buf.len();
            let take = need.min(input.len());
            self.buf.extend_from_slice(&input[..take]);
            input = &input[take..];

            if self.buf.len() == self.current_chunk_ct_len() {
                self.decrypt_current_chunk(out)?;
            }
        }
        Ok(())
    }

    /// Confirm all expected ciphertext chunks were received and authenticated.
    pub fn finish(self) -> Result<()> {
        ensure!(self.chunk_idx == self.num_chunks && self.buf.is_empty(), "truncated ciphertext");
        Ok(())
    }

    fn decrypt_current_chunk(&mut self, out: &mut Vec<u8>) -> Result<()> {
        let is_last = self.chunk_idx + 1 == self.num_chunks;
        let nonce = chunk_nonce(self.chunk_idx, is_last);
        let pt = keys::aead_open(&self.key, &nonce, &self.blob_id, &self.buf)?;
        self.buf.clear();

        let stream_start = self.chunk_idx * BLOB_CHUNK as u64;
        let stream_end = stream_start + pt.len() as u64;

        if self.chunk_idx == 0 {
            ensure!(pt.len() >= 8, "first chunk shorter than length header");
            let declared = u64::from_be_bytes(pt[..8].try_into().expect("8 bytes"));
            ensure!(declared <= self.stream_len - 8, "declared length exceeds stream length");
            ensure!(
                stream_len(declared) == Some(self.stream_len),
                "stream length does not match Padme padded length"
            );
            if let Some(expected) = self.plain_len {
                ensure!(declared == expected, "header length differs from expected plain_len");
            }
            self.plain_len = Some(declared);
        }

        let plain_len = self.plain_len.expect("plain_len set on chunk 0 or from_chunk");
        let file_end = 8 + plain_len; // safe: plain_len <= stream_len - 8

        let data_start = stream_start.max(8);
        let data_end = stream_end.min(file_end);
        if data_start < data_end {
            let s = (data_start - stream_start) as usize;
            let e = (data_end - stream_start) as usize;
            out.extend_from_slice(&pt[s..e]);
        }

        let pad_start = stream_start.max(file_end);
        if pad_start < stream_end {
            let s = (pad_start - stream_start) as usize;
            ensure!(pt[s..].iter().all(|&b| b == 0), "non-zero padding byte");
        }

        self.chunk_idx += 1;
        Ok(())
    }
}
