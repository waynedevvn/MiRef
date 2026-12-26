//! Bridge to the JS `Host` object and safe parsing of `StartOptions` (`web/src/api.ts`).
use ref_core::Platform;
use ref_core::library::MediaLimits;
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;

/// Result of `Host.blobRead`: the slice, or `None` when the store does not hold the blob.
pub type BlobReadFuture = Pin<Box<dyn Future<Output = Option<Vec<u8>>>>>;

/// Host callbacks implemented by the TypeScript shell (or a mock in native tests).
pub trait HostPort: 'static {
    fn now_ms(&self) -> u64;
    fn store_write(&self, name: &str, bytes: Option<&[u8]>);
    fn blob_has(&self, board: &str, hash: &str) -> bool;
    fn blob_open(&self, board: &str, hash: &str, total: u64) -> i32;
    /// `false` when the host could not take the chunk (it threw or returned `false`): the sink fails.
    fn blob_write(&self, sink: i32, chunk: &[u8]) -> bool;
    fn blob_close(&self, sink: i32, ok: bool);
    fn wake(&self);
    /// The core stored a blob (`Host.blobPut`): the shell keeps the bytes, the wasm heap does not.
    fn blob_put(&self, board: &str, hash: &str, bytes: &[u8]) {
        let _ = (board, hash, bytes);
    }
    /// Total byte length of a stored blob (`Host.blobSize`), from the shell's in-memory index.
    fn blob_size(&self, board: &str, hash: &str) -> Option<u64> {
        let _ = (board, hash);
        None
    }
    /// Read `length` bytes of a stored blob from `offset` (`Host.blobRead`), for serving it to peers.
    fn blob_read(&self, board: &str, hash: &str, offset: u64, length: u64) -> BlobReadFuture {
        let _ = (board, hash, offset, length);
        Box::pin(async { None })
    }
    /// `Host.blobNeed`: ends once an original that is not here yet arrived, or did not come in time.
    fn blob_need(&self, board: &str, hash: &str) -> Pin<Box<dyn Future<Output = ()>>> {
        let _ = (board, hash);
        Box::pin(async {})
    }
    /// `Host.blobFetch`: a worker fetches a kept blob, opens and checks it, and the shell stores it. `None`: no worker.
    fn blob_fetch(&self, board: &str, hash: &str, url: &str, key: &[u8; 32], id: &[u8; 16], max: u64) -> Option<BlobFetchFuture> {
        let _ = (board, hash, url, key, id, max);
        None
    }
}

/// Plain size of a blob the shell fetched and stored itself.
pub type BlobFetchFuture = std::pin::Pin<Box<dyn std::future::Future<Output = Result<u64, ref_sync::Elsewhere>>>>;

/// Validated startup options decoded from JS `StartOptions`.
pub struct ParsedStartOptions {
    pub node_key: [u8; 32],
    pub files: BTreeMap<String, Vec<u8>>,
    pub locales: Vec<String>,
    pub platform: Platform,
    pub touch: bool,
    /// `StartOptions.limits` (spec 6.5); `None` keeps the core's default limits.
    pub limits: Option<MediaLimits>,
}

#[cfg(target_arch = "wasm32")]
pub mod js {
    use super::{BlobFetchFuture, BlobReadFuture, HostPort, ParsedStartOptions};
    use ref_core::library::MediaLimits;
    use crate::input::decode_platform;
    use js_sys::{Array, Function, Map, Reflect, Uint8Array};
    use std::collections::BTreeMap;
    use wasm_bindgen::{JsCast, JsValue};

    /// Wraps a JS `Host` object with cached method handles. Never panics on JS exceptions.
    #[derive(Clone)]
    pub struct JsHost {
        this: JsValue,
        now: Function,
        store_write: Function,
        blob_has: Function,
        blob_open: Function,
        blob_write: Function,
        blob_close: Function,
        wake: Function,
        /// Step-2 members, optional so a step-1 host still starts (a viewer never needs them).
        blob_put: Option<Function>,
        blob_read: Option<Function>,
        blob_size: Option<Function>,
        blob_fetch: Option<Function>,
        blob_need: Option<Function>,
    }

    fn require_fn(obj: &JsValue, name: &str) -> Result<Function, JsValue> {
        let val = Reflect::get(obj, &JsValue::from_str(name))
            .map_err(|_| JsValue::from_str(&format!("Host.{name} is not readable")))?;
        val.dyn_into::<Function>()
            .map_err(|_| JsValue::from_str(&format!("Host.{name} must be a function")))
    }

    fn optional_fn(obj: &JsValue, name: &str) -> Option<Function> {
        Reflect::get(obj, &JsValue::from_str(name)).ok()?.dyn_into::<Function>().ok()
    }

    impl JsHost {
        pub fn from_js(host: JsValue) -> Result<Self, JsValue> {
            if !host.is_object() || host.is_null() {
                return Err(JsValue::from_str("Host must be an object"));
            }
            Ok(Self {
                now: require_fn(&host, "now")?,
                store_write: require_fn(&host, "storeWrite")?,
                blob_has: require_fn(&host, "blobHas")?,
                blob_open: require_fn(&host, "blobOpen")?,
                blob_write: require_fn(&host, "blobWrite")?,
                blob_close: require_fn(&host, "blobClose")?,
                wake: require_fn(&host, "wake")?,
                blob_put: optional_fn(&host, "blobPut"),
                blob_read: optional_fn(&host, "blobRead"),
                blob_size: optional_fn(&host, "blobSize"),
                blob_fetch: optional_fn(&host, "blobFetch"),
                blob_need: optional_fn(&host, "blobNeed"),
                this: host,
            })
        }
    }

    impl HostPort for JsHost {
        fn blob_fetch(&self, board: &str, hash: &str, url: &str, key: &[u8; 32], id: &[u8; 16], max: u64) -> Option<BlobFetchFuture> {
            use ref_sync::Elsewhere;
            let args = Array::of2(&board.into(), &hash.into());
            args.push(&url.into());
            args.push(&Uint8Array::from(&key[..]).into());
            args.push(&Uint8Array::from(&id[..]).into());
            args.push(&(max as f64).into());
            let answer = self.blob_fetch.as_ref()?.apply(&self.this, &args).ok()?.dyn_into::<js_sys::Promise>().ok()?;
            Some(Box::pin(async move {
                match wasm_bindgen_futures::JsFuture::from(answer).await {
                    Ok(size) => size.as_f64().filter(|n| *n >= 0.).map(|n| n as u64).ok_or(Elsewhere::Failed),
                    Err(e) => Err(match e.as_string().as_deref() {
                        Some("expired") => Elsewhere::Expired,
                        Some("large") => Elsewhere::Large,
                        _ => Elsewhere::Failed,
                    }),
                }
            }))
        }

        fn now_ms(&self) -> u64 {
            let Ok(val) = self.now.call0(&self.this) else {
                return 0;
            };
            match val.as_f64() {
                Some(ms) if ms.is_finite() && ms >= 0.0 => ms.trunc() as u64,
                _ => 0,
            }
        }

        fn store_write(&self, name: &str, bytes: Option<&[u8]>) {
            let payload = match bytes {
                Some(slice) => Uint8Array::from(slice).into(),
                None => JsValue::NULL,
            };
            let _ = self.store_write.call2(&self.this, &JsValue::from_str(name), &payload);
        }

        fn blob_has(&self, board: &str, hash: &str) -> bool {
            self.blob_has
                .call2(&self.this, &JsValue::from_str(board), &JsValue::from_str(hash))
                .ok()
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
        }

        fn blob_open(&self, board: &str, hash: &str, total: u64) -> i32 {
            self.blob_open
                .call3(
                    &self.this,
                    &JsValue::from_str(board),
                    &JsValue::from_str(hash),
                    &JsValue::from_f64(total as f64),
                )
                .ok()
                .and_then(|v| v.as_f64())
                .filter(|n| n.is_finite())
                .map(|n| n.trunc() as i32)
                .unwrap_or(-1)
        }

        fn blob_write(&self, sink: i32, chunk: &[u8]) -> bool {
            let array = Uint8Array::from(chunk);
            // `void` hosts (undefined) succeed; a throw or an explicit `false` is a lost chunk.
            match self.blob_write.call2(&self.this, &JsValue::from_f64(f64::from(sink)), &array) {
                Ok(v) => v.as_bool() != Some(false),
                Err(_) => false,
            }
        }

        fn blob_close(&self, sink: i32, ok: bool) {
            let _ = self.blob_close.call2(
                &self.this,
                &JsValue::from_f64(f64::from(sink)),
                &JsValue::from_bool(ok),
            );
        }

        fn wake(&self) {
            let _ = self.wake.call0(&self.this);
        }

        fn blob_put(&self, board: &str, hash: &str, bytes: &[u8]) {
            let Some(put) = &self.blob_put else { return };
            let args = js_sys::Array::of3(
                &JsValue::from_str(board),
                &JsValue::from_str(hash),
                &Uint8Array::from(bytes).into(),
            );
            let _ = put.apply(&self.this, &args);
        }

        fn blob_size(&self, board: &str, hash: &str) -> Option<u64> {
            let size = self.blob_size.as_ref()?;
            size.call2(&self.this, &JsValue::from_str(board), &JsValue::from_str(hash))
                .ok()?
                .as_f64()
                .filter(|n| n.is_finite() && *n >= 0.0)
                .map(|n| n.trunc() as u64)
        }

        fn blob_need(&self, board: &str, hash: &str) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()>>> {
            let asked = self.blob_need.as_ref().and_then(|need| need.call2(&self.this, &board.into(), &hash.into()).ok());
            Box::pin(async move {
                if let Some(Ok(promise)) = asked.map(|asked| asked.dyn_into::<js_sys::Promise>()) {
                    let _ = wasm_bindgen_futures::JsFuture::from(promise).await;
                }
            })
        }

        fn blob_read(&self, board: &str, hash: &str, offset: u64, length: u64) -> BlobReadFuture {
            let Some(read) = &self.blob_read else {
                return Box::pin(async { None });
            };
            let args = js_sys::Array::of4(
                &JsValue::from_str(board),
                &JsValue::from_str(hash),
                &JsValue::from_f64(offset as f64),
                &JsValue::from_f64(length as f64),
            );
            let promise = read.apply(&self.this, &args).ok();
            Box::pin(async move {
                let value = match promise?.dyn_into::<js_sys::Promise>() {
                    Ok(p) => wasm_bindgen_futures::JsFuture::from(p).await.ok()?,
                    Err(v) => v,
                };
                value.dyn_into::<Uint8Array>().ok().map(|a| a.to_vec())
            })
        }
    }

    /// Decode `StartOptions` safely without panicking on missing or malformed fields.
    pub fn parse_start_options(options: &JsValue) -> Result<ParsedStartOptions, JsValue> {
        if !options.is_object() || options.is_null() {
            return Err(JsValue::from_str("StartOptions must be an object"));
        }

        let key_val = Reflect::get(options, &JsValue::from_str("nodeKey"))
            .map_err(|_| JsValue::from_str("StartOptions.nodeKey is missing"))?;
        let key_arr: Uint8Array = key_val
            .dyn_into()
            .map_err(|_| JsValue::from_str("StartOptions.nodeKey must be a Uint8Array"))?;
        if key_arr.length() != 32 {
            return Err(JsValue::from_str("StartOptions.nodeKey must be 32 bytes"));
        }
        let mut node_key = [0u8; 32];
        key_arr.copy_to(&mut node_key);

        let mut files = BTreeMap::new();
        if let Ok(files_val) = Reflect::get(options, &JsValue::from_str("files")) {
            if let Ok(map) = files_val.clone().dyn_into::<Map>() {
                if let Ok(Some(iter)) = js_sys::try_iter(&map) {
                    for entry in iter {
                        let Ok(pair) = entry else { continue };
                        let Ok(arr) = pair.dyn_into::<Array>() else { continue };
                        if arr.length() < 2 {
                            continue;
                        }
                        let Some(name) = arr.get(0).as_string() else { continue };
                        if let Ok(bytes) = arr.get(1).dyn_into::<Uint8Array>() {
                            files.insert(name, bytes.to_vec());
                        }
                    }
                }
            } else if files_val.is_object() && !files_val.is_null() {
                // Also accept a plain JS record `{ [name]: Uint8Array }` defensively.
                let obj: js_sys::Object = files_val.clone().unchecked_into();
                let keys = js_sys::Object::keys(&obj);
                for i in 0..keys.length() {
                    let Some(name) = keys.get(i).as_string() else { continue };
                    if let Ok(val) = Reflect::get(&files_val, &JsValue::from_str(&name))
                        && let Ok(bytes) = val.dyn_into::<Uint8Array>()
                    {
                        files.insert(name, bytes.to_vec());
                    }
                }
            }
        }

        let mut locales = Vec::new();
        if let Ok(loc_val) = Reflect::get(options, &JsValue::from_str("locales"))
            && let Ok(arr) = loc_val.dyn_into::<Array>()
        {
            for i in 0..arr.length() {
                if let Some(tag) = arr.get(i).as_string()
                    && !tag.trim().is_empty()
                {
                    locales.push(tag);
                }
            }
        }

        let platform = Reflect::get(options, &JsValue::from_str("platform"))
            .ok()
            .and_then(|v| v.as_string())
            .map(|s| decode_platform(&s))
            .unwrap_or(ref_core::Platform::Mac);

        let touch = Reflect::get(options, &JsValue::from_str("touch"))
            .ok()
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let limits = Reflect::get(options, &JsValue::from_str("limits"))
            .ok()
            .filter(|v| v.is_object())
            .and_then(|v| parse_limits(&v));

        Ok(ParsedStartOptions { node_key, files, locales, platform, touch, limits })
    }

    /// `{ maxFileBytes, maxFiles, maxPixels }`; a missing or bad number keeps the core's default for it.
    fn parse_limits(v: &JsValue) -> Option<MediaLimits> {
        let num = |name: &str| {
            Reflect::get(v, &JsValue::from_str(name))
                .ok()?
                .as_f64()
                .filter(|n| n.is_finite() && *n > 0.0)
        };
        let base = MediaLimits::default();
        Some(MediaLimits {
            max_file_bytes: num("maxFileBytes").map_or(base.max_file_bytes, |n| n as u64),
            max_files: num("maxFiles").map_or(base.max_files, |n| n as usize),
            max_pixels: num("maxPixels").map_or(base.max_pixels, |n| n as u64),
        })
    }
}
