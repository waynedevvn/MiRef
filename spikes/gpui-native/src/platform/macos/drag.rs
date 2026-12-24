//! macOS native drag-and-drop destination and general pasteboard collector.
//!
//! Collects everything AppKit provides (file promises via `NSFilePromiseReceiver`, raw image data,
//! local `public.file-url` / `NSFilenamesPboardType`, `public.url`, `public.html`, and plain text)
//! and hands one [`ref_core::drop::DropPayload`] to the core.
use super::super::{NativeDragEvent, SyncItem, SyncSnapshot};
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2::{class, msg_send};
use objc2_foundation::{NSArray, NSData, NSString};
use ref_core::drop::RawImage;
use std::ffi::{CStr, c_void};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

type ExternalDragEnterFn = extern "C" fn(*mut c_void, *mut AnyObject, f64, f64) -> bool;
type ExternalDragExitFn = extern "C" fn(*mut c_void);
type ExternalDragDropFn = extern "C" fn(*mut c_void, *mut AnyObject, f64, f64) -> bool;

unsafe extern "C" {
    fn gpui_macos_set_external_drag_hooks_for_window(
        window: *mut AnyObject,
        ctx: *mut c_void,
        on_enter: Option<ExternalDragEnterFn>,
        on_exit: Option<ExternalDragExitFn>,
        on_drop: Option<ExternalDragDropFn>,
    );
    fn gpui_macos_clear_external_drag_hooks_for_window(window: *mut AnyObject, ctx: *mut c_void);
}

/// Read in the core's `raw_image_rank` order: encoded files under their own UTI first, the
/// `public.tiff` macOS synthesizes from them last.
const IMAGE_UTIS: &[&str] = &[
    "com.compuserve.gif",
    "org.webmproject.webp",
    "public.webp",
    "public.avif",
    "public.heic",
    "public.heif",
    "public.png",
    "public.jpeg",
    "public.svg-image",
    "org.qoiformat.qoi",
    "com.microsoft.bmp",
    "public.tiff",
];

const URL_UTIS: &[&str] = &[
    "public.url",
    "Apple URL pasteboard type",
    "WebURLsWithTitlesPboardType",
];

const HTML_UTIS: &[&str] = &["public.html", "Apple HTML pasteboard type"];
const TEXT_UTIS: &[&str] = &["public.utf8-plain-text", "NSStringPboardType"];
const PUREREF_UTIS: &[&str] = &["com.trolltech.anymime.pureref--binary", "pureref/binary"];
const MAX_PUREREF_BINARY_BYTES: usize = 16 * 1024 * 1024;
const PROMISE_TIMEOUT: Duration = Duration::from_secs(20);

static DROP_SEQ: AtomicU64 = AtomicU64::new(1);

struct HookCtx {
    sink: Arc<dyn Fn(NativeDragEvent) + Send + Sync>,
    enabled: Arc<AtomicBool>,
}

/// RAII registration of native AppKit external drag hooks scoped to a single GPUI `NSWindow`.
pub struct DragHookGuard {
    window_key: usize,
    raw: *const HookCtx,
}

impl DragHookGuard {
    /// Install native drag destination hooks for `window` on the AppKit main thread.
    pub fn install(
        window: &gpui_kit::Window,
        enabled: Arc<AtomicBool>,
        sink: impl Fn(NativeDragEvent) + Send + Sync + 'static,
    ) -> Self {
        let window_key = super::ns_window_key(window).unwrap_or(0);
        Self::install_for_window_key(window_key, enabled, sink)
    }

    /// Install native drag destination hooks keyed directly by an owning `NSWindow` pointer.
    pub(crate) fn install_for_window_key(
        window_key: usize,
        enabled: Arc<AtomicBool>,
        sink: impl Fn(NativeDragEvent) + Send + Sync + 'static,
    ) -> Self {
        let ctx = Arc::new(HookCtx { sink: Arc::new(sink), enabled });
        let raw = Arc::into_raw(ctx);
        if window_key != 0 {
            unsafe {
                gpui_macos_set_external_drag_hooks_for_window(
                    window_key as *mut AnyObject,
                    raw as *mut c_void,
                    Some(on_drag_enter),
                    Some(on_drag_exit),
                    Some(on_drag_drop),
                );
            }
        }
        Self { window_key, raw }
    }
}

impl Drop for DragHookGuard {
    fn drop(&mut self) {
        unsafe {
            if self.window_key != 0 {
                gpui_macos_clear_external_drag_hooks_for_window(
                    self.window_key as *mut AnyObject,
                    self.raw as *mut c_void,
                );
            }
            let _ = Arc::from_raw(self.raw);
        }
    }
}

/// Read the system general pasteboard synchronously on the main thread for Cmd+V paste.
pub fn read_general_pasteboard() -> SyncSnapshot {
    unsafe {
        let pb: *mut AnyObject = msg_send![class!(NSPasteboard), generalPasteboard];
        if pb.is_null() {
            return SyncSnapshot { items: Vec::new() };
        }
        extract_pasteboard_sync(pb)
    }
}

extern "C" fn on_drag_enter(
    ctx: *mut c_void,
    dragging_info: *mut AnyObject,
    _x: f64,
    _y: f64,
) -> bool {
    if ctx.is_null() || dragging_info.is_null() {
        return false;
    }
    let ctx = unsafe { &*(ctx as *const HookCtx) };
    if !ctx.enabled.load(Ordering::Relaxed) {
        return false;
    }
    let pasteboard: *mut AnyObject = unsafe { msg_send![dragging_info, draggingPasteboard] };
    if pasteboard.is_null() {
        return false;
    }
    let Some(preview) = (unsafe { inspect_drag_pasteboard(pasteboard) }) else {
        return false;
    };
    (ctx.sink)(NativeDragEvent::Entered(preview));
    true
}

extern "C" fn on_drag_exit(ctx: *mut c_void) {
    if ctx.is_null() {
        return;
    }
    let ctx = unsafe { &*(ctx as *const HookCtx) };
    (ctx.sink)(NativeDragEvent::Exited);
}

extern "C" fn on_drag_drop(
    ctx: *mut c_void,
    dragging_info: *mut AnyObject,
    x: f64,
    y: f64,
) -> bool {
    if ctx.is_null() || dragging_info.is_null() {
        return false;
    }
    let ctx = unsafe { &*(ctx as *const HookCtx) };
    (ctx.sink)(NativeDragEvent::Exited);
    if !ctx.enabled.load(Ordering::Relaxed) {
        return false;
    }
    let pasteboard: *mut AnyObject = unsafe { msg_send![dragging_info, draggingPasteboard] };
    if pasteboard.is_null() {
        return false;
    }

    let mut snapshot = unsafe { extract_pasteboard_sync(pasteboard) };
    let linkable_paths = snapshot.linkable_local_paths();
    // Before returning: the screenshot thumbnail deletes its file when the drag ends.
    let kept_dir = snapshot.keep_transient_paths();
    let promise_run = unsafe { start_file_promises(pasteboard) };

    let at = Some([x, y]);
    if promise_run.is_none() && !snapshot.has_local_paths() {
        let payload = snapshot.into_payload_no_files(at, false);
        (ctx.sink)(NativeDragEvent::Dropped(payload));
        return true;
    }

    let sink = ctx.sink.clone();
    let _ = std::thread::Builder::new().name("miref-drop".into()).spawn(move || {
        let (promised_paths, promise_errors, temp_dir) = if let Some(run) = promise_run {
            let (paths, errs) = run.wait_for_completion();
            (paths, errs, Some(run.temp_dir))
        } else {
            (Vec::new(), Vec::new(), None)
        };
        let payload = snapshot.finish_with_files(promised_paths, promise_errors, at, false);
        for dir in temp_dir.into_iter().chain(kept_dir) {
            let _ = std::fs::remove_dir_all(dir);
        }
        if linkable_paths.is_empty() {
            sink(NativeDragEvent::Dropped(payload));
        } else {
            sink(NativeDragEvent::DroppedWithPaths { payload, paths: linkable_paths });
        }
    });
    true
}

/// Wrapper keeping Objective-C `NSFilePromiseReceiver`s and `NSOperationQueue` alive until done.
struct SendObj {
    _inner: Retained<AnyObject>,
}
// SAFETY: ObjC reference-counted objects are only retained/released here after promise completion.
unsafe impl Send for SendObj {}

struct PromiseCollector {
    remaining: usize,
    paths: Vec<PathBuf>,
    errors: Vec<String>,
}

struct ActivePromises {
    temp_dir: PathBuf,
    state: Arc<(Mutex<PromiseCollector>, Condvar)>,
    _queue: SendObj,
    _receivers: Vec<SendObj>,
}

impl ActivePromises {
    fn wait_for_completion(&self) -> (Vec<PathBuf>, Vec<String>) {
        let (lock, cvar) = &*self.state;
        let deadline = Instant::now() + PROMISE_TIMEOUT;
        let mut guard = lock.lock().unwrap();
        while guard.remaining > 0 {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            let (next, res) = cvar.wait_timeout(guard, left).unwrap();
            guard = next;
            if res.timed_out() {
                break;
            }
        }
        (std::mem::take(&mut guard.paths), std::mem::take(&mut guard.errors))
    }
}

unsafe fn start_file_promises(pasteboard: *mut AnyObject) -> Option<ActivePromises> {
    let cls = AnyClass::get(c"NSFilePromiseReceiver")?;
    let cls_obj: *const AnyObject = (cls as *const AnyClass).cast();
    let classes: Retained<AnyObject> = unsafe { msg_send![class!(NSArray), arrayWithObject: cls_obj] };
    let options: Retained<AnyObject> = unsafe { msg_send![class!(NSDictionary), dictionary] };
    let objs: Option<Retained<NSArray<AnyObject>>> =
        unsafe { msg_send![pasteboard, readObjectsForClasses: &*classes, options: &*options] };
    let objs = objs?;
    let count = objs.len();
    if count == 0 {
        return None;
    }

    let seq = DROP_SEQ.fetch_add(1, Ordering::Relaxed);
    let temp_dir = std::env::temp_dir().join(format!("miref-drop-{}-{seq}", std::process::id()));
    if std::fs::create_dir_all(&temp_dir).is_err() {
        return None;
    }
    let ns_dir = NSString::from_str(&temp_dir.to_string_lossy());
    let dest_url: Option<Retained<AnyObject>> =
        unsafe { msg_send![class!(NSURL), fileURLWithPath: &*ns_dir, isDirectory: Bool::YES] };
    let Some(dest_url) = dest_url else {
        let _ = std::fs::remove_dir_all(&temp_dir);
        return None;
    };
    let queue: Retained<AnyObject> = unsafe { msg_send![class!(NSOperationQueue), new] };
    let empty_opts: Retained<AnyObject> = unsafe { msg_send![class!(NSDictionary), dictionary] };

    let mut receivers: Vec<Retained<AnyObject>> = Vec::with_capacity(count);
    for i in 0..count {
        let rec: Option<Retained<AnyObject>> = unsafe { msg_send![&*objs, objectAtIndex: i] };
        if let Some(rec) = rec {
            receivers.push(rec);
        }
    }
    if receivers.is_empty() {
        let _ = std::fs::remove_dir_all(&temp_dir);
        return None;
    }

    // Reserve at least 1 expected callback per receiver; adjust upward if a legacy multi-file
    // receiver reports multiple fileNames once receivePromisedFilesAtDestination starts.
    let state = Arc::new((
        Mutex::new(PromiseCollector {
            remaining: receivers.len(),
            paths: Vec::new(),
            errors: Vec::new(),
        }),
        Condvar::new(),
    ));

    let mut held = Vec::with_capacity(receivers.len());
    for rec in receivers {
        let st = state.clone();
        let reader = RcBlock::new(move |file_url: *mut AnyObject, error: *mut AnyObject| {
            let mut guard = st.0.lock().unwrap();
            if error.is_null() && !file_url.is_null() {
                let path: *mut NSString = unsafe { msg_send![file_url, path] };
                if let Some(p) = unsafe { ns_string_to_rust(path) }
                    && !p.is_empty()
                {
                    guard.paths.push(PathBuf::from(p));
                }
            } else if !error.is_null() {
                let desc: *mut NSString = unsafe { msg_send![error, localizedDescription] };
                if let Some(msg) = unsafe { ns_string_to_rust(desc) } {
                    guard.errors.push(msg);
                }
            }
            guard.remaining = guard.remaining.saturating_sub(1);
            st.1.notify_all();
        });
        let _: () = unsafe {
            msg_send![
                &*rec,
                receivePromisedFilesAtDestination: &*dest_url,
                options: &*empty_opts,
                operationQueue: &*queue,
                reader: &*reader
            ]
        };
        let file_names: Option<Retained<NSArray<NSString>>> = unsafe { msg_send![&*rec, fileNames] };
        if let Some(extra) = file_names.and_then(|n| n.len().checked_sub(1))
            && extra > 0
        {
            let mut guard = state.0.lock().unwrap();
            guard.remaining += extra;
        }
        held.push(SendObj { _inner: rec });
    }

    Some(ActivePromises {
        temp_dir,
        state,
        _queue: SendObj { _inner: queue },
        _receivers: held,
    })
}

/// Inspect `pasteboard` during `draggingEntered:` to decide acceptance and optional preview label.
/// Returns `Some(preview)` when the drag should be accepted, `None` when it should be declined.
unsafe fn inspect_drag_pasteboard(pasteboard: *mut AnyObject) -> Option<Option<(String, usize)>> {
    let types: *mut NSArray<NSString> = unsafe { msg_send![pasteboard, types] };
    let types = unsafe { types.as_ref() }?;
    let type_names: Vec<String> = types.iter().map(|s| s.to_string()).collect();

    // Local files (public.file-url or NSFilenamesPboardType): show filename preview.
    let local_paths = unsafe { collect_preview_local_paths(pasteboard, &type_names) };
    if let Some(first) = local_paths.first() {
        let label = first
            .file_name()
            .and_then(|n| n.to_str())
            .map(|n| (n.to_owned(), local_paths.len().saturating_sub(1)));
        return Some(label);
    }

    let has_promise = unsafe { pasteboard_has_file_promises(&type_names) };
    let has_image = type_names
        .iter()
        .any(|t| IMAGE_UTIS.contains(&t.as_str()) || t == "public.image");
    let has_url = type_names.iter().any(|t| URL_UTIS.contains(&t.as_str()));

    if has_promise || has_image || has_url {
        let preview = unsafe { preview_from_urls(pasteboard) };
        return Some(preview);
    }

    // HTML is accepted only when it appears to contain an <img>, <picture>, <video>, or <source>.
    for uti in HTML_UTIS {
        if type_names.iter().any(|t| t == uti) {
            let html = unsafe { read_html_from_object(pasteboard, uti) };
            if html.as_deref().is_some_and(html_has_media_tag) {
                return Some(None);
            }
        }
    }

    // Plain text is accepted on drag only when it is a valid http:// or https:// URL.
    for uti in TEXT_UTIS {
        if type_names.iter().any(|t| t == uti) {
            let text = unsafe { read_string_from_object(pasteboard, uti) };
            if let Some(url) = text.as_deref().and_then(|t| ref_core::media::validate_http_url(t).ok()) {
                return Some(url_preview_label(&url).map(|name| (name, 0)));
            }
        }
    }

    None
}

fn html_has_media_tag(html: &str) -> bool {
    let lower = html.to_ascii_lowercase();
    lower.contains("<img") || lower.contains("<picture") || lower.contains("<video") || lower.contains("<source")
}

unsafe fn pasteboard_has_file_promises(type_names: &[String]) -> bool {
    if let Some(cls) = AnyClass::get(c"NSFilePromiseReceiver") {
        let promise_types: *mut NSArray<NSString> = unsafe { msg_send![cls, readableDraggedTypes] };
        if let Some(promise_types) = unsafe { promise_types.as_ref() } {
            for pt in promise_types {
                let s = pt.to_string();
                if type_names.iter().any(|t| t == &s) {
                    return true;
                }
            }
        }
    }
    type_names.iter().any(|t| {
        t == "com.apple.pasteboard.promised-file-content-type"
            || t == "com.apple.NSFilePromiseItemMetaData"
            || t == "Apple files promise pasteboard type"
    })
}

unsafe fn collect_preview_local_paths(pasteboard: *mut AnyObject, type_names: &[String]) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if type_names.iter().any(|t| t == "public.file-url") {
        let pb_items: *mut NSArray<AnyObject> = unsafe { msg_send![pasteboard, pasteboardItems] };
        if let Some(pb_items) = unsafe { pb_items.as_ref() } {
            for item in pb_items {
                let item_ptr = Retained::as_ptr(&item).cast_mut();
                if let Some(raw) = unsafe { read_string_from_object(item_ptr, "public.file-url") }
                    && let Some(path) = unsafe { file_url_to_path(&raw) }
                {
                    paths.push(path);
                }
            }
        }
    }
    if paths.is_empty() {
        paths = unsafe { read_legacy_filenames(pasteboard) };
    }
    paths
}

unsafe fn preview_from_urls(pasteboard: *mut AnyObject) -> Option<(String, usize)> {
    let mut urls = Vec::new();
    let pb_items: *mut NSArray<AnyObject> = unsafe { msg_send![pasteboard, pasteboardItems] };
    if let Some(pb_items) = unsafe { pb_items.as_ref() } {
        for item in pb_items {
            let item_ptr = Retained::as_ptr(&item).cast_mut();
            if let Some(url) = unsafe { read_string_from_object(item_ptr, "public.url") }
                && ref_core::media::validate_http_url(&url).is_ok()
            {
                urls.push(url);
            }
        }
    }
    if urls.is_empty() {
        urls.extend(unsafe { read_url_plist(pasteboard, "Apple URL pasteboard type") });
        urls.extend(unsafe { read_web_urls_with_titles(pasteboard) });
        urls.retain(|u| ref_core::media::validate_http_url(u).is_ok());
    }
    let first = urls.first()?;
    let label = url_preview_label(first)?;
    Some((label, urls.len().saturating_sub(1)))
}

fn url_preview_label(url: &str) -> Option<String> {
    let trimmed = url.split(['?', '#']).next().unwrap_or(url).trim_end_matches('/');
    let rest = trimmed.split_once("://").map_or(trimmed, |(_, r)| r);
    let (host, path) = rest.split_once('/').map_or((rest, ""), |(h, p)| (h, p));
    let seg = path.rsplit('/').next().unwrap_or("").trim();
    let chosen = if !seg.is_empty() && seg.contains('.') { seg } else { host };
    let clean: String = chosen.chars().take(40).collect();
    (!clean.is_empty()).then_some(clean)
}

pub(super) unsafe fn extract_pasteboard_sync(pasteboard: *mut AnyObject) -> SyncSnapshot {
    let mut items = Vec::new();
    let pb_items: *mut NSArray<AnyObject> = unsafe { msg_send![pasteboard, pasteboardItems] };
    if let Some(pb_items) = unsafe { pb_items.as_ref() } {
        for pb_item in pb_items {
            let ptr = Retained::as_ptr(&pb_item).cast_mut();
            let item = unsafe { extract_pasteboard_item(ptr) };
            if !item.local_paths.is_empty()
                || !item.images.is_empty()
                || !item.urls.is_empty()
                || !item.html.is_empty()
                || item.text.is_some()
                || item.pureref_binary.is_some()
            {
                items.push(item);
            }
        }
    }

    // Pasteboard-level fallback for legacy NSFilenamesPboardType.
    if items.iter().all(|i| i.local_paths.is_empty()) {
        let legacy = unsafe { read_legacy_filenames(pasteboard) };
        if !legacy.is_empty() {
            if let Some(first) = items.first_mut() {
                first.local_paths = legacy;
            } else {
                items.push(SyncItem { local_paths: legacy, ..Default::default() });
            }
        }
    }

    // Pasteboard-level fallback for NSURLPboardType / WebURLsWithTitlesPboardType.
    if items.iter().all(|i| i.urls.is_empty()) {
        let mut urls = unsafe { read_url_plist(pasteboard, "Apple URL pasteboard type") };
        urls.extend(unsafe { read_web_urls_with_titles(pasteboard) });
        let mut web_urls = Vec::new();
        let mut file_paths = Vec::new();
        for u in urls {
            if u.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("file:")) {
                if let Some(path) = unsafe { file_url_to_path(&u) } {
                    file_paths.push(path);
                }
            } else if !u.trim().is_empty() {
                web_urls.push(u);
            }
        }
        if !file_paths.is_empty() && items.iter().all(|i| i.local_paths.is_empty()) {
            if let Some(first) = items.first_mut() {
                first.local_paths = file_paths;
            } else {
                items.push(SyncItem { local_paths: file_paths, ..Default::default() });
            }
        }
        if !web_urls.is_empty() {
            if let Some(first) = items.first_mut() {
                first.urls = web_urls;
            } else {
                items.push(SyncItem { urls: web_urls, ..Default::default() });
            }
        }
    }

    // Pasteboard-level fallback when an app wrote image/HTML/text only at the pasteboard level.
    if items.is_empty() {
        let fallback = unsafe { extract_pasteboard_item(pasteboard) };
        if !fallback.local_paths.is_empty()
            || !fallback.images.is_empty()
            || !fallback.urls.is_empty()
            || !fallback.html.is_empty()
            || fallback.text.is_some()
            || fallback.pureref_binary.is_some()
        {
            items.push(fallback);
        }
    }

    SyncSnapshot { items }
}

pub(super) unsafe fn extract_pasteboard_item(obj: *mut AnyObject) -> SyncItem {
    if let Some(text) = unsafe { read_data_from_object(obj, super::MIREF_ITEMS_UTI) }
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .and_then(super::super::clipboard_items_text)
    {
        return SyncItem { text: Some(text), ..Default::default() };
    }
    let mut out = SyncItem::default();

    // 1. Local file URL.
    if let Some(raw) = unsafe { read_string_from_object(obj, "public.file-url") }
        && let Some(path) = unsafe { file_url_to_path(&raw) }
    {
        out.local_paths.push(path);
    }

    // PureRef clipboard binary (macOS Qt anymime UTI), read first: its companion image is bounded.
    for &uti in PUREREF_UTIS {
        if let Some(bytes) = unsafe { read_data_from_object_max(obj, uti, MAX_PUREREF_BINARY_BYTES) }
            && !bytes.is_empty()
        {
            out.pureref_binary = Some(bytes);
            break;
        }
    }

    // 2. Raw image data (collect the first non-empty image in UTI priority order to avoid copying huge TIFFs unnecessarily).
    // A file on disk wins: Finder also offers its icon as a TIFF, and copying it only slows the drop.
    let image_cap = super::super::clipboard_image_cap(out.pureref_binary.is_some());
    for &uti in if out.local_paths.is_empty() { IMAGE_UTIS } else { &[] } {
        if let Some(bytes) = unsafe { read_data_from_object_max(obj, uti, image_cap) }
            && !bytes.is_empty()
        {
            out.images.push(RawImage { uti: uti.to_owned(), bytes });
            break;
        }
    }

    // 3. Web URLs.
    if let Some(raw_url) = unsafe { read_string_from_object(obj, "public.url") } {
        let trimmed = raw_url.trim();
        if trimmed.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("file:")) {
            if out.local_paths.is_empty()
                && let Some(path) = unsafe { file_url_to_path(trimmed) }
            {
                out.local_paths.push(path);
            }
        } else if !trimmed.is_empty() {
            out.urls.push(trimmed.to_owned());
        }
    }
    if out.urls.is_empty() {
        for u in unsafe { read_url_plist(obj, "Apple URL pasteboard type") } {
            if !u.trim().is_empty() && !u.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("file:")) {
                out.urls.push(u);
            }
        }
    }

    // 4. HTML fragments.
    for &uti in HTML_UTIS {
        if let Some(html) = unsafe { read_html_from_object(obj, uti) } {
            out.html.push(html);
            break;
        }
    }

    // 5. Plain text.
    for &uti in TEXT_UTIS {
        if let Some(text) = unsafe { read_string_from_object(obj, uti) }
            && !text.is_empty()
        {
            out.text = Some(text);
            break;
        }
    }

    out
}

unsafe fn read_legacy_filenames(pasteboard: *mut AnyObject) -> Vec<PathBuf> {
    let ns_type = NSString::from_str("NSFilenamesPboardType");
    let plist: *mut AnyObject = unsafe { msg_send![pasteboard, propertyListForType: &*ns_type] };
    if plist.is_null() {
        return Vec::new();
    }
    let arr: *mut NSArray<NSString> = plist.cast();
    let Some(arr) = (unsafe { arr.as_ref() }) else {
        return Vec::new();
    };
    arr.iter()
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .collect()
}

unsafe fn read_url_plist(obj: *mut AnyObject, uti: &str) -> Vec<String> {
    let ns_type = NSString::from_str(uti);
    let plist: *mut AnyObject = unsafe { msg_send![obj, propertyListForType: &*ns_type] };
    if plist.is_null() {
        return Vec::new();
    }
    let arr_cls = class!(NSArray);
    let is_arr: Bool = unsafe { msg_send![plist, isKindOfClass: arr_cls] };
    if !is_arr.as_bool() {
        return Vec::new();
    }
    let count: usize = unsafe { msg_send![plist, count] };
    if count == 0 {
        return Vec::new();
    }
    let first: *mut AnyObject = unsafe { msg_send![plist, objectAtIndex: 0usize] };
    if first.is_null() {
        return Vec::new();
    }
    let str_cls = class!(NSString);
    let is_str: Bool = unsafe { msg_send![first, isKindOfClass: str_cls] };
    if is_str.as_bool()
        && let Some(s) = unsafe { ns_string_to_rust(first.cast()) }
        && !s.trim().is_empty()
    {
        return vec![s];
    }
    Vec::new()
}

unsafe fn read_web_urls_with_titles(pasteboard: *mut AnyObject) -> Vec<String> {
    let ns_type = NSString::from_str("WebURLsWithTitlesPboardType");
    let plist: *mut AnyObject = unsafe { msg_send![pasteboard, propertyListForType: &*ns_type] };
    if plist.is_null() {
        return Vec::new();
    }
    let arr_cls = class!(NSArray);
    let is_arr: Bool = unsafe { msg_send![plist, isKindOfClass: arr_cls] };
    if !is_arr.as_bool() {
        return Vec::new();
    }
    let count: usize = unsafe { msg_send![plist, count] };
    if count == 0 {
        return Vec::new();
    }
    let urls_arr: *mut AnyObject = unsafe { msg_send![plist, objectAtIndex: 0usize] };
    if urls_arr.is_null() {
        return Vec::new();
    }
    let is_sub_arr: Bool = unsafe { msg_send![urls_arr, isKindOfClass: arr_cls] };
    if !is_sub_arr.as_bool() {
        return Vec::new();
    }
    let n: usize = unsafe { msg_send![urls_arr, count] };
    let str_cls = class!(NSString);
    let mut out = Vec::new();
    for i in 0..n {
        let elem: *mut AnyObject = unsafe { msg_send![urls_arr, objectAtIndex: i] };
        if elem.is_null() {
            continue;
        }
        let is_str: Bool = unsafe { msg_send![elem, isKindOfClass: str_cls] };
        if is_str.as_bool()
            && let Some(s) = unsafe { ns_string_to_rust(elem.cast()) }
            && !s.trim().is_empty()
        {
            out.push(s);
        }
    }
    out
}

unsafe fn read_string_from_object(obj: *mut AnyObject, uti: &str) -> Option<String> {
    let ns_type = NSString::from_str(uti);
    let s: *mut NSString = unsafe { msg_send![obj, stringForType: &*ns_type] };
    unsafe { ns_string_to_rust(s) }
}

unsafe fn read_data_from_object(obj: *mut AnyObject, uti: &str) -> Option<Vec<u8>> {
    let ns_type = NSString::from_str(uti);
    let data: *mut NSData = unsafe { msg_send![obj, dataForType: &*ns_type] };
    unsafe { data.as_ref() }.map(NSData::to_vec)
}

/// Like [`read_data_from_object`], but checks `NSData.length` before copying any byte.
unsafe fn read_data_from_object_max(obj: *mut AnyObject, uti: &str, max: usize) -> Option<Vec<u8>> {
    let ns_type = NSString::from_str(uti);
    let data: *mut NSData = unsafe { msg_send![obj, dataForType: &*ns_type] };
    let data = unsafe { data.as_ref() }?;
    (data.len() <= max).then(|| data.to_vec())
}

unsafe fn read_html_from_object(obj: *mut AnyObject, uti: &str) -> Option<String> {
    if let Some(text) = unsafe { read_string_from_object(obj, uti) }
        && !text.trim().is_empty()
    {
        return Some(text);
    }
    let bytes = unsafe { read_data_from_object(obj, uti) }?;
    decode_html_bytes(&bytes)
}

fn decode_html_bytes(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() {
        return None;
    }
    // Firefox on macOS often encodes public.html as UTF-16LE with BOM.
    if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xFE {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let s = String::from_utf16_lossy(&units);
        return (!s.trim().is_empty()).then_some(s);
    }
    if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        let s = String::from_utf16_lossy(&units);
        return (!s.trim().is_empty()).then_some(s);
    }
    let s = String::from_utf8_lossy(bytes).into_owned();
    (!s.trim().is_empty()).then_some(s)
}

unsafe fn file_url_to_path(raw: &str) -> Option<PathBuf> {
    let ns_str = NSString::from_str(raw.trim());
    let url: *mut AnyObject = unsafe { msg_send![class!(NSURL), URLWithString: &*ns_str] };
    if url.is_null() {
        return None;
    }
    let is_file: Bool = unsafe { msg_send![url, isFileURL] };
    if !is_file.as_bool() {
        return None;
    }
    let resolved: *mut AnyObject = unsafe { msg_send![url, filePathURL] };
    let target = if resolved.is_null() { url } else { resolved };
    let path: *mut NSString = unsafe { msg_send![target, path] };
    unsafe { ns_string_to_rust(path) }
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

unsafe fn ns_string_to_rust(ns: *mut NSString) -> Option<String> {
    let ns = unsafe { ns.as_ref() }?;
    let c_ptr = ns.UTF8String();
    if c_ptr.is_null() {
        return None;
    }
    Some(unsafe { CStr::from_ptr(c_ptr) }.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn dropping_one_window_drag_guard_leaves_sibling_window_guard_intact() {
        let win_a = 0xDEAD_1000usize;
        let win_b = 0xDEAD_2000usize;
        let exits_a = Arc::new(AtomicUsize::new(0));
        let exits_b = Arc::new(AtomicUsize::new(0));

        let exits_a_cb = exits_a.clone();
        let guard_a = DragHookGuard::install_for_window_key(
            win_a,
            Arc::new(AtomicBool::new(true)),
            move |ev| {
                if matches!(ev, NativeDragEvent::Exited) {
                    exits_a_cb.fetch_add(1, Ordering::Relaxed);
                }
            },
        );
        let exits_b_cb = exits_b.clone();
        let guard_b = DragHookGuard::install_for_window_key(
            win_b,
            Arc::new(AtomicBool::new(true)),
            move |ev| {
                if matches!(ev, NativeDragEvent::Exited) {
                    exits_b_cb.fetch_add(1, Ordering::Relaxed);
                }
            },
        );

        let raw_b = guard_b.raw as *mut c_void;
        // Drop Window A's guard first; Window B's context must remain live and callable.
        drop(guard_a);
        assert_eq!(Arc::strong_count(&exits_a), 1);
        assert_eq!(Arc::strong_count(&exits_b), 2);

        on_drag_exit(raw_b);
        assert_eq!(exits_b.load(Ordering::Relaxed), 1);

        drop(guard_b);
        assert_eq!(Arc::strong_count(&exits_b), 1);
    }
}
