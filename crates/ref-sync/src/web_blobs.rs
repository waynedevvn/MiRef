//! Keeper blobs through the browser's own download.
//!
//! In a page every QUIC packet is decrypted by our code on the one main thread; loading 40 MB of pictures kept it busy
//! for 4.5 of 5.6 s (25/12/2026). `fetch` does that work outside the page. The keeper hands out a web address for a
//! board's blobs (`BlobReq::Pass`); what comes is the same ciphertext, checked the same way. Whatever goes wrong here,
//! the blob comes over the keeper connection as before.
//!
//! Desktop apps have no such limit and never ask: there [`WebPasses`] is empty.

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
pub(crate) struct WebPasses;

#[cfg(target_arch = "wasm32")]
pub(crate) use web::{Reader, WebPasses};

/// The file in a whole kept blob, checked against its hash (for a worker that has the ciphertext in one piece).
pub fn open_kept_blob(key: [u8; 32], id: [u8; 16], hash: &str, ciphertext: &[u8]) -> anyhow::Result<Vec<u8>> {
    let mut dec = ref_keep::blob::Decryptor::new(key, id, ciphertext.len() as u64)?;
    let mut out = Vec::with_capacity(ciphertext.len());
    dec.push(ciphertext, &mut out)?;
    dec.finish()?;
    anyhow::ensure!(blake3::hash(&out).to_hex().as_str() == hash, "blob failed verification");
    Ok(out)
}

/// `bytes 65552-99999/100000`: where the body starts, and the whole length.
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn content_range(value: &str) -> Option<(u64, u64)> {
    let (range, total) = value.trim().strip_prefix("bytes ")?.split_once('/')?;
    Some((range.split_once('-')?.0.trim().parse().ok()?, total.trim().parse().ok()?))
}

#[cfg(target_arch = "wasm32")]
mod web {
    use crate::keeper::{read_msg, write_msg};
    use crate::rt::{self, Instant};
    use anyhow::{Context as _, Result, anyhow, ensure};
    use iroh::endpoint::Connection;
    use js_sys::Uint8Array;
    use ref_keep::wire::{BlobPassResp, BlobReq};
    use std::collections::HashMap;
    use std::time::Duration;
    use wasm_bindgen::{JsCast as _, JsValue};
    use wasm_bindgen_futures::JsFuture;

    /// Ask for a new address this long before the old one ends.
    const MARGIN: Duration = Duration::from_secs(30);
    /// After a failure everything goes over the keeper connection for this long.
    const REST: Duration = Duration::from_secs(60);

    /// The web addresses one keeper connection gave this page.
    #[derive(Default)]
    pub(crate) struct WebPasses(tokio::sync::Mutex<State>);

    #[derive(Default)]
    struct State {
        by_board: HashMap<[u8; 16], (String, Instant)>,
        rest_until: Option<Instant>,
        /// This keeper has none to give.
        never: bool,
    }

    impl WebPasses {
        /// The whole blob, fetched, checked and stored away from this thread: its plain size, or `None`: read it here.
        pub(crate) async fn elsewhere(&self, conn: &Connection, keep: [u8; 16], board: &str, blob: &crate::KeptBlob, max: u64,
            store: &dyn crate::BlobIo, wait: Duration) -> Option<u64>
        {
            let mut stale = None;
            for _ in 0..2 {
                let address = self.address(conn, keep, stale.as_deref(), wait).await?;
                let url = format!("{address}{}", ref_keep::encode_hex(&blob.id));
                match store.fetch_elsewhere(board, &blob.hash, &url, &blob.key, &blob.id, max)?.await {
                    Ok(size) => return Some(size),
                    Err(crate::Elsewhere::Expired) => stale = Some(address),
                    Err(crate::Elsewhere::Large | crate::Elsewhere::Failed) => return None,
                }
            }
            None
        }

        /// The ciphertext of `id` from `offset` on: `(total, offset, body)`, or `None`: use the keeper connection.
        pub(crate) async fn open(&self, conn: &Connection, keep: [u8; 16], id: &[u8; 16], offset: u64, wait: Duration)
            -> Option<(u64, u64, Reader)>
        {
            let mut stale = None;
            for _ in 0..2 {
                let address = self.address(conn, keep, stale.as_deref(), wait).await?;
                match rt::timeout(wait, Reader::get(&format!("{address}{}", ref_keep::encode_hex(id)), offset)).await {
                    Ok(Ok(Got::Body(total, offset, reader))) => return Some((total, offset, reader)),
                    // The pass is over, or the keeper started again: once more with a new one.
                    Ok(Ok(Got::Status(403))) => stale = Some(address),
                    // The keeper connection says it better.
                    Ok(Ok(Got::Status(404))) => return None,
                    Ok(Ok(Got::Status(_)) | Err(_)) | Err(_) => break,
                }
            }
            self.0.lock().await.rest_until = Some(Instant::now() + REST);
            None
        }

        /// One question at a time: the others wait for its answer.
        async fn address(&self, conn: &Connection, keep: [u8; 16], stale: Option<&str>, wait: Duration) -> Option<String> {
            let mut state = self.0.lock().await;
            let now = Instant::now();
            if state.never || state.rest_until.is_some_and(|t| t > now) { return None; }
            if let Some((address, until)) = state.by_board.get(&keep)
                && *until > now + MARGIN && stale != Some(address.as_str())
            {
                return Some(address.clone());
            }
            let ask = async {
                let (mut send, mut recv) = conn.open_bi().await?;
                write_msg(&mut send, &BlobReq::Pass(keep)).await?;
                send.finish()?;
                read_msg::<BlobPassResp>(&mut recv).await
            };
            match rt::timeout(wait, ask).await {
                Ok(Ok(BlobPassResp::Ok { url, ttl_ms })) if allowed(&url) => {
                    state.by_board.insert(keep, (url.clone(), now + Duration::from_millis(ttl_ms.into())));
                    Some(url)
                }
                Ok(Ok(BlobPassResp::Refused { .. })) => { state.rest_until = Some(now + REST); None }
                _ => { state.never = true; None }
            }
        }
    }

    fn allowed(url: &str) -> bool {
        url.starts_with("https://") || (cfg!(debug_assertions) && url.starts_with("http://127.0.0.1:"))
    }

    fn js(e: JsValue) -> anyhow::Error { anyhow!("fetch: {}", e.as_string().unwrap_or_else(|| format!("{e:?}"))) }

    enum Got { Body(u64, u64, Reader), Status(u16) }

    /// The body of one download; dropping it ends the download.
    pub(crate) struct Reader {
        body: web_sys::ReadableStreamDefaultReader,
        abort: web_sys::AbortController,
        /// A piece larger than the caller's buffer, and how much of it is used.
        piece: Option<(Uint8Array, u32)>,
    }

    impl Drop for Reader {
        fn drop(&mut self) { self.abort.abort(); }
    }

    /// Ends a request that is given up before its answer came.
    struct Guard(Option<web_sys::AbortController>);
    impl Drop for Guard {
        fn drop(&mut self) { if let Some(abort) = &self.0 { abort.abort(); } }
    }

    impl Reader {
        async fn get(url: &str, offset: u64) -> Result<Got> {
            let window = web_sys::window().context("no window")?;
            let abort = web_sys::AbortController::new().map_err(js)?;
            let mut guard = Guard(Some(abort.clone()));
            let init = web_sys::RequestInit::new();
            init.set_method("GET");
            init.set_mode(web_sys::RequestMode::Cors);
            init.set_credentials(web_sys::RequestCredentials::Omit);
            init.set_cache(web_sys::RequestCache::NoStore);
            init.set_signal(Some(&abort.signal()));
            if offset > 0 {
                let headers = web_sys::Headers::new().map_err(js)?;
                headers.set("Range", &format!("bytes={offset}-")).map_err(js)?;
                init.set_headers(&headers);
            }
            let resp: web_sys::Response = JsFuture::from(window.fetch_with_str_and_init(url, &init)).await.map_err(js)?
                .dyn_into().map_err(js)?;
            let header = |name| resp.headers().get(name).ok().flatten();
            let (total, start) = match resp.status() {
                200 => (header("Content-Length").and_then(|v| v.parse().ok()).context("no length")?, 0),
                206 => {
                    let (start, total) = header("Content-Range").as_deref().and_then(super::content_range).context("no range")?;
                    ensure!(start == offset, "answered from {start}, asked from {offset}");
                    (total, start)
                }
                other => return Ok(Got::Status(other)),
            };
            let body = resp.body().context("no body")?.get_reader().unchecked_into();
            guard.0 = None;
            Ok(Got::Body(total, start, Reader { body, abort, piece: None }))
        }

        /// The next bytes into `buf`; `None` at the end.
        pub(crate) async fn read(&mut self, buf: &mut [u8]) -> Result<Option<usize>> {
            loop {
                if let Some((piece, used)) = &mut self.piece {
                    let n = (piece.length() - *used).min(buf.len() as u32);
                    if n > 0 {
                        piece.subarray(*used, *used + n).copy_to(&mut buf[..n as usize]);
                        *used += n;
                        return Ok(Some(n as usize));
                    }
                    self.piece = None;
                }
                let next = JsFuture::from(self.body.read()).await.map_err(js)?;
                let field = |name: &str| js_sys::Reflect::get(&next, &name.into()).map_err(js);
                if field("done")?.is_truthy() { return Ok(None); }
                self.piece = Some((field("value")?.dyn_into().map_err(js)?, 0));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_kept_blob_in_one_piece_opens_and_a_changed_one_does_not() {
        for len in [0usize, 5, 65_528, 65_536, 200_000] {
            let file: Vec<u8> = (0..len).map(|i| (i * 7 % 251) as u8).collect();
            let (key, id, hash) = ([3u8; 32], [4u8; 16], blake3::hash(&file).to_hex().to_string());
            let mut enc = ref_keep::blob::Encryptor::new(key, id, len as u64).unwrap();
            let mut ct = Vec::new();
            enc.push(&file, &mut ct).unwrap();
            enc.finish(&mut ct).unwrap();
            assert_eq!(super::open_kept_blob(key, id, &hash, &ct).unwrap(), file, "{len}");
            assert!(super::open_kept_blob(key, id, &"0".repeat(64), &ct).is_err());
            assert!(super::open_kept_blob(key, id, &hash, &ct[..ct.len() - 1]).is_err());
            ct[1] ^= 1;
            assert!(super::open_kept_blob(key, id, &hash, &ct).is_err());
        }
    }

    #[test]
    fn a_partial_answer_says_where_it_starts() {
        assert_eq!(super::content_range("bytes 65552-99999/100000"), Some((65_552, 100_000)));
        for bad in ["", "bytes */100", "bytes 5-9/*", "items 1-2/3"] { assert_eq!(super::content_range(bad), None, "{bad}"); }
    }
}
