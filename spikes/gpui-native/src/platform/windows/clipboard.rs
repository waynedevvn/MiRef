//! Windows clipboard read/write and shared data-format decoders (CF_HDROP, PNG/GIF/WebP/JPEG,
//! CF_DIBV5/CF_DIB, "HTML Format" CF_HTML, UniformResourceLocatorW, and CF_UNICODETEXT).
use super::super::{SyncItem, SyncSnapshot};
use ref_core::drop::RawImage;
use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::LazyLock;
use std::time::Duration;
use windows::Win32::Foundation::{HANDLE, HGLOBAL, HWND};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, RegisterClipboardFormatW,
    SetClipboardData,
};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::System::Ole::{CF_DIB, CF_DIBV5, CF_HDROP, CF_TEXT, CF_TIFF, CF_UNICODETEXT};
use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
use windows::core::{Owned, PCWSTR, w};

const DRAGDROP_GET_FILES_COUNT: u32 = 0xFFFF_FFFF;
const CLIPBOARD_OPEN_ATTEMPTS: usize = 6;
const CLIPBOARD_RETRY_DELAY: Duration = Duration::from_millis(10);
const MAX_PUREREF_BINARY_BYTES: usize = 16 * 1024 * 1024;

static CF_MIREF_ITEMS: LazyLock<u32> = LazyLock::new(|| register_format(w!("MiRef Items")));
pub(super) static CF_GIF: LazyLock<u32> = LazyLock::new(|| register_format(w!("GIF")));
pub(super) static CF_IMAGE_GIF: LazyLock<u32> = LazyLock::new(|| register_format(w!("image/gif")));
pub(super) static CF_IMAGE_WEBP: LazyLock<u32> = LazyLock::new(|| register_format(w!("image/webp")));
pub(super) static CF_WEBP: LazyLock<u32> = LazyLock::new(|| register_format(w!("WebP")));
pub(super) static CF_PNG: LazyLock<u32> = LazyLock::new(|| register_format(w!("PNG")));
pub(super) static CF_IMAGE_PNG: LazyLock<u32> = LazyLock::new(|| register_format(w!("image/png")));
pub(super) static CF_JFIF: LazyLock<u32> = LazyLock::new(|| register_format(w!("JFIF")));
pub(super) static CF_IMAGE_JPEG: LazyLock<u32> = LazyLock::new(|| register_format(w!("image/jpeg")));
pub(super) static CF_IMAGE_AVIF: LazyLock<u32> = LazyLock::new(|| register_format(w!("image/avif")));
pub(super) static CF_IMAGE_HEIC: LazyLock<u32> = LazyLock::new(|| register_format(w!("image/heic")));
pub(super) static CF_IMAGE_HEIF: LazyLock<u32> = LazyLock::new(|| register_format(w!("image/heif")));
pub(super) static CF_IMAGE_SVG: LazyLock<u32> = LazyLock::new(|| register_format(w!("image/svg+xml")));
pub(super) static CF_IMAGE_QOI: LazyLock<u32> = LazyLock::new(|| register_format(w!("image/qoi")));
pub(super) static CF_IMAGE_BMP: LazyLock<u32> = LazyLock::new(|| register_format(w!("image/bmp")));
pub(super) static CF_HTML: LazyLock<u32> = LazyLock::new(|| register_format(w!("HTML Format")));
pub(super) static CF_URL_W: LazyLock<u32> =
    LazyLock::new(|| register_format(w!("UniformResourceLocatorW")));
pub(super) static CF_URL_A: LazyLock<u32> =
    LazyLock::new(|| register_format(w!("UniformResourceLocator")));
pub(super) static CF_FILE_GROUP_DESCRIPTOR_W: LazyLock<u32> =
    LazyLock::new(|| register_format(w!("FileGroupDescriptorW")));
pub(super) static CF_FILE_GROUP_DESCRIPTOR_A: LazyLock<u32> =
    LazyLock::new(|| register_format(w!("FileGroupDescriptor")));
pub(super) static CF_FILE_CONTENTS: LazyLock<u32> =
    LazyLock::new(|| register_format(w!("FileContents")));
// Qt registers custom QMimeData formats on Windows as `application/x-qt-windows-mime;value="<mime>"`
// or as the raw MIME name itself (`pureref/binary`), depending on Qt version / QLastResortMimes.
pub(super) static CF_PUREREF_QT_MIME: LazyLock<u32> = LazyLock::new(|| {
    register_format(w!("application/x-qt-windows-mime;value=\"pureref/binary\""))
});
pub(super) static CF_PUREREF_BINARY: LazyLock<u32> =
    LazyLock::new(|| register_format(w!("pureref/binary")));
pub(super) static CF_PUREREF_ANYMIME: LazyLock<u32> =
    LazyLock::new(|| register_format(w!("com.trolltech.anymime.pureref--binary")));

fn register_format(name: PCWSTR) -> u32 {
    let id = unsafe { RegisterClipboardFormatW(name) };
    if id == 0 {
        eprintln!(
            "miref: RegisterClipboardFormatW failed: {}",
            std::io::Error::last_os_error()
        );
    }
    id
}

/// Priority-ordered registered raw image clipboard formats `(format_id, core_uti)`, in the core's
/// `raw_image_rank` order. Every one is an encoded file a source registered under its own type, so
/// all of them precede the `CF_DIBV5`/`CF_DIB` bitmaps Windows synthesizes.
pub(super) fn registered_image_formats() -> [(u32, &'static str); 14] {
    [
        (*CF_GIF, "com.compuserve.gif"),
        (*CF_IMAGE_GIF, "com.compuserve.gif"),
        (*CF_IMAGE_WEBP, "image/webp"),
        (*CF_WEBP, "image/webp"),
        (*CF_IMAGE_AVIF, "image/avif"),
        (*CF_IMAGE_HEIC, "image/heic"),
        (*CF_IMAGE_HEIF, "image/heif"),
        (*CF_PNG, "public.png"),
        (*CF_IMAGE_PNG, "public.png"),
        (*CF_JFIF, "public.jpeg"),
        (*CF_IMAGE_JPEG, "public.jpeg"),
        (*CF_IMAGE_SVG, "image/svg+xml"),
        (*CF_IMAGE_QOI, "image/qoi"),
        (*CF_IMAGE_BMP, "image/bmp"),
    ]
}

struct ClipboardGuard;

impl ClipboardGuard {
    fn open(owner: Option<HWND>) -> Option<Self> {
        for attempt in 0..CLIPBOARD_OPEN_ATTEMPTS {
            if unsafe { OpenClipboard(owner) }.is_ok() {
                return Some(Self);
            }
            if attempt + 1 < CLIPBOARD_OPEN_ATTEMPTS {
                std::thread::sleep(CLIPBOARD_RETRY_DELAY);
            }
        }
        eprintln!(
            "miref: OpenClipboard failed after {CLIPBOARD_OPEN_ATTEMPTS} attempts: {}",
            std::io::Error::last_os_error()
        );
        None
    }

    fn open_for_write() -> Option<Self> {
        let owner = super::fallback_owner_hwnd_raw().map(|raw| HWND(raw as *mut _));
        let guard = Self::open(owner)?;
        if let Err(err) = unsafe { EmptyClipboard() } {
            eprintln!("miref: EmptyClipboard failed: {err}");
            return None;
        }
        Some(guard)
    }
}

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        if let Err(err) = unsafe { CloseClipboard() } {
            eprintln!("miref: CloseClipboard failed: {err}");
        }
    }
}

pub(super) struct LockedGlobal {
    global: HGLOBAL,
    ptr: *const u8,
    size: usize,
}

impl LockedGlobal {
    pub(super) fn lock(global: HGLOBAL) -> Option<Self> {
        if global.is_invalid() {
            return None;
        }
        let size = unsafe { GlobalSize(global) };
        let ptr = unsafe { GlobalLock(global) };
        if ptr.is_null() {
            return None;
        }
        Some(Self { global, ptr: ptr as *const u8, size })
    }

    pub(super) fn as_bytes(&self) -> &[u8] {
        if self.size == 0 {
            return &[];
        }
        unsafe { std::slice::from_raw_parts(self.ptr, self.size) }
    }
}

impl Drop for LockedGlobal {
    fn drop(&mut self) {
        let _ = unsafe { GlobalUnlock(self.global) };
    }
}

fn read_clipboard_bytes(format: u32) -> Option<Vec<u8>> {
    read_clipboard_bytes_max(format, usize::MAX)
}

/// Read one clipboard format, refusing it before copying when its `GlobalSize` exceeds `max`.
fn read_clipboard_bytes_max(format: u32, max: usize) -> Option<Vec<u8>> {
    if format == 0 {
        return None;
    }
    let handle = unsafe { GetClipboardData(format) }.ok()?;
    let locked = LockedGlobal::lock(HGLOBAL(handle.0))?;
    if locked.size > max {
        return None;
    }
    let bytes = locked.as_bytes();
    (!bytes.is_empty()).then(|| bytes.to_vec())
}

/// Read files, raw images (PNG/GIF/WebP/JPEG/CF_DIBV5/CF_DIB), URLs, HTML ("HTML Format"),
/// or plain text from the Windows clipboard into the shared `SyncSnapshot`.
pub fn read_clipboard() -> SyncSnapshot {
    // File promises (Outlook, browsers) through the same bounded `IDataObject` reader as a drop,
    // before the clipboard is opened here (OLE opens it itself while reading `FileContents`).
    // Promised `.url` shortcuts come back as URLs (or local paths) on the same item.
    let promised = super::drag::clipboard_promised_files();

    let Some(_guard) = ClipboardGuard::open(None) else {
        return if promised.promised_files.is_empty() && promised.urls.is_empty() && promised.local_paths.is_empty() {
            SyncSnapshot::default()
        } else {
            SyncSnapshot { items: vec![promised] }
        };
    };
    if let Some(text) = read_clipboard_bytes(*CF_MIREF_ITEMS)
        .and_then(|bytes| decode_utf8_nul(&bytes))
        .and_then(super::super::clipboard_items_text)
    {
        return SyncSnapshot { items: vec![SyncItem { text: Some(text), ..Default::default() }] };
    }
    let mut item = promised;

    // 1. Local files (CF_HDROP).
    if let Ok(handle) = unsafe { GetClipboardData(CF_HDROP.0 as u32) }
        && let Some(locked) = LockedGlobal::lock(HGLOBAL(handle.0))
    {
        let hdrop = HDROP(locked.ptr as *mut _);
        item.local_paths.extend(read_hdrop_paths(hdrop));
    }

    // PureRef clipboard binary (Qt custom Windows clipboard format), read first: its companion
    // image is bounded.
    for fmt in [*CF_PUREREF_QT_MIME, *CF_PUREREF_BINARY, *CF_PUREREF_ANYMIME] {
        if let Some(bytes) = read_clipboard_bytes_max(fmt, MAX_PUREREF_BINARY_BYTES)
            && !bytes.is_empty()
        {
            item.pureref_binary = Some(bytes);
            break;
        }
    }
    let image_cap = super::super::clipboard_image_cap(item.pureref_binary.is_some());

    // 2. Raw images in priority order (registered encoded formats, then CF_DIBV5 > CF_DIB).
    for (fmt, uti) in registered_image_formats() {
        if let Some(bytes) = read_clipboard_bytes_max(fmt, image_cap)
            && ref_core::library::probe_media(&bytes).is_some_and(|(mime, _, _)| mime.starts_with("image/"))
        {
            item.images.push(RawImage { uti: uti.to_owned(), bytes });
            break;
        }
    }
    if item.images.is_empty() {
        for dib_fmt in [CF_DIBV5.0 as u32, CF_DIB.0 as u32] {
            if let Some(bytes) = read_clipboard_bytes_max(dib_fmt, image_cap)
                && let Some(raw) = super::super::dib::dib_to_raw_image_max(&bytes, image_cap)
            {
                item.images.push(raw);
                break;
            }
        }
    }

    // 3. Web URLs (UniformResourceLocatorW / UniformResourceLocator).
    let raw_url = read_clipboard_bytes(*CF_URL_W)
        .and_then(|b| decode_utf16_nul(&b))
        .or_else(|| read_clipboard_bytes(*CF_URL_A).and_then(|b| decode_utf8_nul(&b)));
    if let Some(url) = raw_url {
        push_url_or_file(&mut item, &url);
    }

    // 4. HTML ("HTML Format" / CF_HTML with img/srcset and SourceURL).
    if let Some(bytes) = read_clipboard_bytes(*CF_HTML)
        && let Some(html) = parse_cf_html(&bytes)
    {
        item.html.push(html);
    }

    // 5. Plain text (CF_UNICODETEXT, fallback CF_TEXT).
    let text = read_clipboard_bytes(CF_UNICODETEXT.0 as u32)
        .and_then(|b| decode_utf16_nul(&b))
        .or_else(|| read_clipboard_bytes(CF_TEXT.0 as u32).and_then(|b| decode_utf8_nul(&b)));
    if let Some(text) = text
        && !text.is_empty()
    {
        item.text = Some(text);
    }

    if item.promised_files.is_empty()
        && item.local_paths.is_empty()
        && item.images.is_empty()
        && item.urls.is_empty()
        && item.html.is_empty()
        && item.text.as_deref().is_none_or(|t| t.is_empty())
        && item.pureref_binary.is_none()
    {
        return SyncSnapshot::default();
    }
    SyncSnapshot { items: vec![item] }
}

/// Write plain UTF-16 text to the Windows clipboard with brief lock retry.
/// Registered clipboard formats for an encoded image MIME (a PNG goes in as the "PNG" rendition itself).
fn exact_formats(mime: &str) -> Vec<u32> {
    match mime {
        "image/jpeg" => vec![*CF_JFIF, *CF_IMAGE_JPEG],
        "image/gif" => vec![*CF_GIF, *CF_IMAGE_GIF],
        "image/webp" => vec![*CF_IMAGE_WEBP, *CF_WEBP],
        "image/avif" => vec![*CF_IMAGE_AVIF],
        "image/heic" => vec![*CF_IMAGE_HEIC],
        "image/heif" => vec![*CF_IMAGE_HEIF],
        "image/svg+xml" => vec![*CF_IMAGE_SVG],
        "image/qoi" => vec![*CF_IMAGE_QOI],
        "image/bmp" => vec![*CF_IMAGE_BMP],
        "image/tiff" => vec![CF_TIFF.0 as u32],
        _ => Vec::new(),
    }
}

/// ONE clipboard item: the private payload, the exact encoded image under its registered formats, and the PNG
/// rendition (the bytes themselves for a PNG, else `compat`) as "PNG", CF_DIBV5 and CF_DIB.
pub fn write_clipboard_image(text: &str, mime: &str, bytes: &[u8], compat: Option<&[u8]>) {
    let plan = super::super::plan_image_clipboard(text, mime, bytes, compat);
    if plan.is_empty() {
        return;
    }
    let bitmaps = plan.png.and_then(png_to_bitmaps);
    let Some(_guard) = ClipboardGuard::open_for_write() else {
        return;
    };
    if let Some(items) = plan.items {
        set_clipboard_items(items);
    }
    if let Some((exact_mime, exact_bytes)) = plan.exact {
        for format in exact_formats(exact_mime) {
            set_clipboard_bytes(format, exact_bytes);
        }
    }
    if let Some(png) = plan.png {
        set_clipboard_bytes(*CF_PNG, png);
    }
    if let Some((dibv5, dib)) = bitmaps {
        set_clipboard_bytes(CF_DIBV5.0 as u32, &dibv5);
        set_clipboard_bytes(CF_DIB.0 as u32, &dib);
    }
}

/// Copy bytes into a movable global block and hand it to the open clipboard.
fn set_clipboard_bytes(format: u32, bytes: &[u8]) {
    let global = match unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1)) } {
        Ok(g) => unsafe { Owned::new(g) },
        Err(err) => {
            eprintln!("miref: GlobalAlloc for clipboard failed: {err}");
            return;
        }
    };
    let ptr = unsafe { GlobalLock(*global) };
    if ptr.is_null() {
        eprintln!("miref: GlobalLock for clipboard failed");
        return;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr as *mut u8, bytes.len());
        let _ = GlobalUnlock(*global);
    }
    match unsafe { SetClipboardData(format, Some(HANDLE(global.0))) } {
        // Windows now owns the HGLOBAL memory.
        Ok(_) => std::mem::forget(global),
        Err(err) => eprintln!("miref: SetClipboardData({format}) failed: {err}"),
    }
}

/// Decode a PNG into bottom-up 32-bit straight-alpha BGRA bitmaps: a `BITMAPV5HEADER` DIB with an explicit
/// alpha mask (CF_DIBV5, read by apps that keep transparency) and a `BITMAPINFOHEADER` BI_RGB DIB (CF_DIB).
fn png_to_bitmaps(png: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(png));
    decoder.set_transformations(png::Transformations::normalize_to_color8() | png::Transformations::ALPHA);
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()?];
    let frame = reader.next_frame(&mut buf).ok()?;
    let (w, h) = (frame.width as usize, frame.height as usize);
    let channels = match frame.color_type {
        png::ColorType::Rgba => 4,
        png::ColorType::GrayscaleAlpha => 2,
        _ => return None,
    };
    let size = (w * h * 4) as u32;
    let mut pixels = Vec::with_capacity(w * h * 4);
    for row in (0..h).rev() {
        let line = &buf[row * frame.line_size..row * frame.line_size + w * channels];
        for px in line.chunks_exact(channels) {
            let (r, g, b, a) = if channels == 4 { (px[0], px[1], px[2], px[3]) } else { (px[0], px[0], px[0], px[1]) };
            pixels.extend_from_slice(&[b, g, r, a]);
        }
    }
    let common = |out: &mut Vec<u8>, header: u32, compression: u32| {
        out.extend_from_slice(&header.to_le_bytes());
        out.extend_from_slice(&(w as i32).to_le_bytes());
        out.extend_from_slice(&(h as i32).to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(&compression.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&[0; 16]);
    };
    let mut dib = Vec::with_capacity(40 + pixels.len());
    common(&mut dib, 40, 0); // BI_RGB
    dib.extend_from_slice(&pixels);
    let mut v5 = Vec::with_capacity(124 + pixels.len());
    common(&mut v5, 124, 3); // BI_BITFIELDS
    for mask in [0x00FF_0000u32, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000] {
        v5.extend_from_slice(&mask.to_le_bytes());
    }
    v5.extend_from_slice(b"BGRs"); // LCS_sRGB, little-endian 'sRGB'
    v5.extend_from_slice(&[0; 36 + 12]); // endpoints, gamma
    v5.extend_from_slice(&4u32.to_le_bytes()); // LCS_GM_IMAGES
    v5.extend_from_slice(&[0; 12]); // profile data, profile size, reserved
    debug_assert_eq!(v5.len(), 124);
    v5.extend_from_slice(&pixels);
    Some((v5, dib))
}

pub fn write_clipboard_text(text: &str) {
    let Some(_guard) = ClipboardGuard::open_for_write() else {
        return;
    };
    set_clipboard_utf16(text);
}

/// Put the private payload and optional PNG (with its CF_DIBV5/CF_DIB bitmaps) on the clipboard.
pub fn write_clipboard_rich(text: &str, png: Option<&[u8]>) {
    let plan = super::super::plan_rich_clipboard(text, png);
    if plan.is_empty() {
        return;
    }
    let bitmaps = plan.png.and_then(png_to_bitmaps);
    let Some(_guard) = ClipboardGuard::open_for_write() else {
        return;
    };
    if let Some(items) = plan.items {
        set_clipboard_items(items);
    }
    if let Some(plain) = &plan.plain_text {
        set_clipboard_utf16(plain);
    }
    if let Some(png) = plan.png {
        set_clipboard_bytes(*CF_PNG, png);
    }
    if let Some((dibv5, dib)) = bitmaps {
        set_clipboard_bytes(CF_DIBV5.0 as u32, &dibv5);
        set_clipboard_bytes(CF_DIB.0 as u32, &dib);
    }
}

fn set_clipboard_items(text: &str) {
    let format = *CF_MIREF_ITEMS;
    if format == 0 {
        return;
    }
    // A terminator separates the UTF-8 payload from any HGLOBAL allocation padding.
    let mut bytes = text.as_bytes().to_vec();
    bytes.push(0);
    set_clipboard_bytes(format, &bytes);
}

/// Write UTF-16 text into the already-open, emptied clipboard.
fn set_clipboard_utf16(text: &str) {
    let clean: Cow<'_, str> = if text.contains('\0') {
        Cow::Owned(text.replace('\0', " "))
    } else {
        Cow::Borrowed(text)
    };
    let wide: Vec<u16> = clean.encode_utf16().chain(std::iter::once(0)).collect();
    let byte_len = wide.len() * std::mem::size_of::<u16>();
    let global = match unsafe { GlobalAlloc(GMEM_MOVEABLE, byte_len) } {
        Ok(g) => unsafe { Owned::new(g) },
        Err(err) => {
            eprintln!("miref: GlobalAlloc for clipboard failed: {err}");
            return;
        }
    };
    let ptr = unsafe { GlobalLock(*global) };
    if ptr.is_null() {
        eprintln!("miref: GlobalLock for clipboard failed");
        return;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr as *mut u16, wide.len());
        let _ = GlobalUnlock(*global);
    }
    match unsafe { SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(global.0))) } {
        Ok(_) => {
            // SetClipboardData succeeded — Windows now owns the HGLOBAL memory.
            std::mem::forget(global);
        }
        Err(err) => {
            eprintln!("miref: SetClipboardData(CF_UNICODETEXT) failed: {err}");
        }
    }
}

/// Extract all file paths from a Win32 `HDROP` structure.
pub(super) fn read_hdrop_paths(hdrop: HDROP) -> Vec<PathBuf> {
    let count = unsafe { DragQueryFileW(hdrop, DRAGDROP_GET_FILES_COUNT, None) };
    let mut paths = Vec::with_capacity(count as usize);
    for idx in 0..count {
        let len = unsafe { DragQueryFileW(hdrop, idx, None) } as usize;
        if len == 0 {
            continue;
        }
        let mut buf = vec![0u16; len + 1];
        let copied = unsafe { DragQueryFileW(hdrop, idx, Some(&mut buf)) } as usize;
        if copied == 0 {
            continue;
        }
        let s = String::from_utf16_lossy(&buf[..copied]);
        if !s.is_empty() {
            paths.push(PathBuf::from(s));
        }
    }
    paths
}

pub(super) fn push_url_or_file(item: &mut SyncItem, raw: &str) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return;
    }
    if trimmed.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("file:")) {
        if item.local_paths.is_empty()
            && let Some(path) = file_url_to_windows_path(trimmed)
        {
            item.local_paths.push(path);
        }
    } else if !item.urls.iter().any(|u| u == trimmed) {
        item.urls.push(trimmed.to_owned());
    }
}

pub(super) fn decode_utf16_nul(bytes: &[u8]) -> Option<String> {
    let words_len = bytes.len() / 2;
    if words_len == 0 {
        return None;
    }
    let mut units = Vec::with_capacity(words_len);
    for chunk in bytes.chunks_exact(2) {
        let u = u16::from_le_bytes([chunk[0], chunk[1]]);
        if u == 0 {
            break;
        }
        units.push(u);
    }
    let s = String::from_utf16_lossy(&units);
    (!s.is_empty()).then_some(s)
}

pub(super) fn decode_utf8_nul(bytes: &[u8]) -> Option<String> {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let s = String::from_utf8_lossy(&bytes[..end]).into_owned();
    (!s.is_empty()).then_some(s)
}

/// Parse Windows `"HTML Format"` (`CF_HTML`) payload into an HTML fragment.
/// Preserves `SourceURL` via a `<base href="...">` prefix when valid so relative `<img src>`
/// attributes resolve cleanly inside `ref_core::drop::extract_html_media`.
pub(super) fn parse_cf_html(bytes: &[u8]) -> Option<String> {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let data = &bytes[..end];
    if data.is_empty() {
        return None;
    }

    let mut start_html: Option<usize> = None;
    let mut end_html: Option<usize> = None;
    let mut start_frag: Option<usize> = None;
    let mut end_frag: Option<usize> = None;
    let mut source_url: Option<String> = None;

    // Inspect the ASCII CF_HTML header block (always before the first '<').
    let header_end = data.iter().position(|&b| b == b'<').unwrap_or(data.len().min(2048));
    let header_str = String::from_utf8_lossy(&data[..header_end]);
    for line in header_str.lines() {
        let line = line.trim();
        if let Some(v) = line.strip_prefix("StartHTML:") {
            start_html = v.trim().parse().ok();
        } else if let Some(v) = line.strip_prefix("EndHTML:") {
            end_html = v.trim().parse().ok();
        } else if let Some(v) = line.strip_prefix("StartFragment:") {
            start_frag = v.trim().parse().ok();
        } else if let Some(v) = line.strip_prefix("EndFragment:") {
            end_frag = v.trim().parse().ok();
        } else if let Some(v) = line.strip_prefix("SourceURL:") {
            let trimmed = v.trim();
            if ref_core::media::validate_http_url(trimmed).is_ok() {
                source_url = Some(trimmed.to_owned());
            }
        }
    }

    let full = String::from_utf8_lossy(data);
    let fragment = if let (Some(s), Some(e)) = (start_frag, end_frag)
        && s < e
        && e <= data.len()
    {
        String::from_utf8_lossy(&data[s..e]).into_owned()
    } else if let Some(s) = full.find("<!--StartFragment-->")
        && let Some(rel_e) = full[s + 20..].find("<!--EndFragment-->")
    {
        full[s + 20..s + 20 + rel_e].to_owned()
    } else if let (Some(s), Some(e)) = (start_html, end_html)
        && s < e
        && e <= data.len()
    {
        String::from_utf8_lossy(&data[s..e]).into_owned()
    } else if header_end < data.len() {
        String::from_utf8_lossy(&data[header_end..]).into_owned()
    } else {
        full.into_owned()
    };

    let trimmed = fragment.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Some(base) = source_url
        && !trimmed.to_ascii_lowercase().contains("<base")
    {
        let escaped = base
            .replace('&', "&amp;")
            .replace('"', "&quot;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        return Some(format!(r#"<base href="{escaped}">{trimmed}"#));
    }

    Some(trimmed.to_owned())
}

/// Re-export the shared platform-neutral `CF_DIBV5` / `CF_DIB` decoder (`platform::dib`) so
/// clipboard and OLE drag share one implementation that is also unit-tested on macOS/Linux.
pub(super) use super::super::dib::dib_to_raw_image;

/// Parse a Windows `.url` Internet Shortcut file (`[InternetShortcut]\r\nURL=https://...`).
pub(super) fn parse_internet_shortcut_url(bytes: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(bytes);
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("URL=").or_else(|| trimmed.strip_prefix("url=")) {
            let url = rest.trim();
            if ref_core::media::validate_http_url(url).is_ok() {
                return Some(url.to_owned());
            }
        }
    }
    None
}

/// Convert a `file:///` or `file://host/share/...` URL into a Windows `PathBuf`.
pub(super) fn file_url_to_windows_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    let rest = trimmed
        .get(5..)
        .filter(|_| trimmed.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("file:")))?;
    let path_part = if let Some(after_slashes) = rest.strip_prefix("///") {
        after_slashes.to_owned()
    } else if let Some(after_slashes) = rest.strip_prefix("//") {
        if let Some(local) = after_slashes.strip_prefix("localhost/") {
            local.to_owned()
        } else {
            format!(r"\\{}", after_slashes.replace('/', r"\"))
        }
    } else {
        rest.trim_start_matches('/').to_owned()
    };
    let decoded = percent_decode(&path_part);
    let normalized = decoded.replace('/', r"\");
    (!normalized.is_empty()).then(|| PathBuf::from(normalized))
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub(super) fn html_has_media_tag(html: &str) -> bool {
    let lower = html.to_ascii_lowercase();
    lower.contains("<img")
        || lower.contains("<picture")
        || lower.contains("<video")
        || lower.contains("<source")
}

pub(super) fn url_preview_label(url: &str) -> Option<String> {
    let trimmed = url.split(['?', '#']).next().unwrap_or(url).trim_end_matches('/');
    let rest = trimmed.split_once("://").map_or(trimmed, |(_, r)| r);
    let (host, path) = rest.split_once('/').map_or((rest, ""), |(h, p)| (h, p));
    let seg = path.rsplit('/').next().unwrap_or("").trim();
    let chosen = if !seg.is_empty() && seg.contains('.') { seg } else { host };
    let clean: String = chosen.chars().take(40).collect();
    (!clean.is_empty()).then_some(clean)
}
