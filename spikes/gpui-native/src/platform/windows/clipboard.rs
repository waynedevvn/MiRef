//! Windows clipboard read/write and shared data-format decoders (CF_HDROP, PNG/GIF/WebP/JPEG,
//! CF_DIBV5/CF_DIB, "HTML Format" CF_HTML, UniformResourceLocatorW, and CF_UNICODETEXT).
use super::super::{SyncItem, SyncSnapshot};
use ref_core::drop::RawImage;
use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::LazyLock;
use std::time::Duration;
use windows::Win32::Foundation::{HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, RegisterClipboardFormatW,
    SetClipboardData,
};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::System::Ole::{CF_DIB, CF_DIBV5, CF_HDROP, CF_TEXT, CF_UNICODETEXT};
use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
use windows::core::{Owned, PCWSTR, w};

const DRAGDROP_GET_FILES_COUNT: u32 = 0xFFFF_FFFF;
const CLIPBOARD_OPEN_ATTEMPTS: usize = 6;
const CLIPBOARD_RETRY_DELAY: Duration = Duration::from_millis(10);

// Win32 DIB compression constants (BI_*).
const BI_RGB: u32 = 0;
const BI_BITFIELDS: u32 = 3;
const BI_JPEG: u32 = 4;
const BI_PNG: u32 = 5;
const BI_ALPHABITFIELDS: u32 = 6;
const MAX_DIB_DIM: u32 = 32_768;

pub(super) static CF_GIF: LazyLock<u32> = LazyLock::new(|| register_format(w!("GIF")));
pub(super) static CF_IMAGE_GIF: LazyLock<u32> = LazyLock::new(|| register_format(w!("image/gif")));
pub(super) static CF_IMAGE_WEBP: LazyLock<u32> = LazyLock::new(|| register_format(w!("image/webp")));
pub(super) static CF_WEBP: LazyLock<u32> = LazyLock::new(|| register_format(w!("WebP")));
pub(super) static CF_PNG: LazyLock<u32> = LazyLock::new(|| register_format(w!("PNG")));
pub(super) static CF_IMAGE_PNG: LazyLock<u32> = LazyLock::new(|| register_format(w!("image/png")));
pub(super) static CF_JFIF: LazyLock<u32> = LazyLock::new(|| register_format(w!("JFIF")));
pub(super) static CF_IMAGE_JPEG: LazyLock<u32> = LazyLock::new(|| register_format(w!("image/jpeg")));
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

/// Priority-ordered registered raw image clipboard formats `(format_id, core_uti)`.
pub(super) fn registered_image_formats() -> [(u32, &'static str); 8] {
    [
        (*CF_GIF, "com.compuserve.gif"),
        (*CF_IMAGE_GIF, "com.compuserve.gif"),
        (*CF_IMAGE_WEBP, "image/webp"),
        (*CF_WEBP, "image/webp"),
        (*CF_PNG, "public.png"),
        (*CF_IMAGE_PNG, "public.png"),
        (*CF_JFIF, "public.jpeg"),
        (*CF_IMAGE_JPEG, "public.jpeg"),
    ]
}

struct ClipboardGuard;

impl ClipboardGuard {
    fn open() -> Option<Self> {
        for attempt in 0..CLIPBOARD_OPEN_ATTEMPTS {
            if unsafe { OpenClipboard(None) }.is_ok() {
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
    if format == 0 {
        return None;
    }
    let handle = unsafe { GetClipboardData(format) }.ok()?;
    let locked = LockedGlobal::lock(HGLOBAL(handle.0))?;
    let bytes = locked.as_bytes();
    (!bytes.is_empty()).then(|| bytes.to_vec())
}

/// Read files, raw images (PNG/GIF/WebP/JPEG/CF_DIBV5/CF_DIB), URLs, HTML ("HTML Format"),
/// or plain text from the Windows clipboard into the shared `SyncSnapshot`.
pub fn read_clipboard() -> SyncSnapshot {
    let Some(_guard) = ClipboardGuard::open() else {
        return SyncSnapshot::default();
    };

    let mut item = SyncItem::default();

    // 1. Local files (CF_HDROP).
    if let Ok(handle) = unsafe { GetClipboardData(CF_HDROP.0 as u32) }
        && let Some(locked) = LockedGlobal::lock(HGLOBAL(handle.0))
    {
        let hdrop = HDROP(locked.ptr as *mut _);
        item.local_paths = read_hdrop_paths(hdrop);
    }

    // 2. Raw images in priority order (GIF > WebP > PNG > JPEG > CF_DIBV5 > CF_DIB).
    for (fmt, uti) in registered_image_formats() {
        if let Some(bytes) = read_clipboard_bytes(fmt)
            && ref_core::library::sniff_mime_and_dims(&bytes).0.starts_with("image/")
        {
            item.images.push(RawImage { uti: uti.to_owned(), bytes });
            break;
        }
    }
    if item.images.is_empty() {
        for dib_fmt in [CF_DIBV5.0 as u32, CF_DIB.0 as u32] {
            if let Some(bytes) = read_clipboard_bytes(dib_fmt)
                && let Some(raw) = dib_to_raw_image(&bytes)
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
    {
        return SyncSnapshot::default();
    }
    SyncSnapshot { items: vec![item] }
}

/// Write plain UTF-16 text to the Windows clipboard with brief lock retry.
/// Put a PNG on the clipboard as "PNG" (keeps alpha) and as CF_DIB (for apps that only read bitmaps).
pub fn write_clipboard_png(png: &[u8]) {
    let dib = png_to_dib(png);
    let Some(_guard) = ClipboardGuard::open() else {
        return;
    };
    if let Err(err) = unsafe { EmptyClipboard() } {
        eprintln!("miref: EmptyClipboard failed: {err}");
        return;
    }
    set_clipboard_bytes(*CF_PNG, png);
    if let Some(dib) = dib {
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

/// Decode a PNG into a bottom-up 32-bit BGRA DIB (BITMAPINFOHEADER + pixels).
fn png_to_dib(png: &[u8]) -> Option<Vec<u8>> {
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
    let mut out = Vec::with_capacity(40 + w * h * 4);
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(w as i32).to_le_bytes());
    out.extend_from_slice(&(h as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&[0; 4]); // BI_RGB
    out.extend_from_slice(&((w * h * 4) as u32).to_le_bytes());
    out.extend_from_slice(&[0; 16]);
    for row in (0..h).rev() {
        let line = &buf[row * frame.line_size..row * frame.line_size + w * channels];
        for px in line.chunks_exact(channels) {
            let (r, g, b, a) = if channels == 4 { (px[0], px[1], px[2], px[3]) } else { (px[0], px[0], px[0], px[1]) };
            out.extend_from_slice(&[b, g, r, a]);
        }
    }
    Some(out)
}

pub fn write_clipboard_text(text: &str) {
    let Some(_guard) = ClipboardGuard::open() else {
        return;
    };
    if let Err(err) = unsafe { EmptyClipboard() } {
        eprintln!("miref: EmptyClipboard failed: {err}");
        return;
    }
    set_clipboard_utf16(text);
}

/// Put text, a PNG and a CF_DIB into ONE clipboard item; an empty `text` writes the image alone.
pub fn write_clipboard_rich(text: &str, png: Option<&[u8]>) {
    let dib = png.and_then(png_to_dib);
    let Some(_guard) = ClipboardGuard::open() else {
        return;
    };
    if let Err(err) = unsafe { EmptyClipboard() } {
        eprintln!("miref: EmptyClipboard failed: {err}");
        return;
    }
    if !text.is_empty() {
        set_clipboard_utf16(text);
    }
    if let Some(png) = png {
        set_clipboard_bytes(*CF_PNG, png);
    }
    if let Some(dib) = dib {
        set_clipboard_bytes(CF_DIB.0 as u32, &dib);
    }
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

/// Convert raw `CF_DIBV5` or `CF_DIB` clipboard/drag bytes into a core [`RawImage`].
///
/// Decodes 24-bit and 32-bit uncompressed DIBs directly into lossless PNG so `CF_DIBV5`
/// alpha masks are preserved accurately and Windows GDI's all-zero-alpha 32bpp quirk never
/// produces invisible images; falls back to wrapping a `BITMAPFILEHEADER` for indexed/RLE DIBs.
pub(super) fn dib_to_raw_image(dib: &[u8]) -> Option<RawImage> {
    if dib.len() < 40 {
        return None;
    }
    let header_size = u32::from_le_bytes(dib[0..4].try_into().ok()?) as usize;
    if header_size < 40 || header_size > dib.len() {
        return None;
    }
    let width_i32 = i32::from_le_bytes(dib[4..8].try_into().ok()?);
    let height_i32 = i32::from_le_bytes(dib[8..12].try_into().ok()?);
    let bit_count = u16::from_le_bytes(dib[14..16].try_into().ok()?);
    let compression = u32::from_le_bytes(dib[16..20].try_into().ok()?);
    let colors_used = u32::from_le_bytes(dib[32..36].try_into().ok()?);

    if width_i32 <= 0 || height_i32 == 0 {
        return None;
    }
    let width = width_i32 as u32;
    let height = height_i32.unsigned_abs();
    if width > MAX_DIB_DIM || height > MAX_DIB_DIM {
        return None;
    }

    // Embedded PNG / JPEG inside BITMAPV4/V5HEADER.
    if compression == BI_PNG {
        let payload = dib.get(header_size..)?.to_vec();
        return (!payload.is_empty()).then_some(RawImage { uti: "public.png".into(), bytes: payload });
    }
    if compression == BI_JPEG {
        let payload = dib.get(header_size..)?.to_vec();
        return (!payload.is_empty()).then_some(RawImage { uti: "public.jpeg".into(), bytes: payload });
    }

    // Compute exact offset from start of DIB to pixel array.
    // For BITMAPINFOHEADER (40 bytes), BI_BITFIELDS appends 3 DWORD masks (12 bytes) and
    // BI_ALPHABITFIELDS appends 4 DWORD masks (16 bytes). For BITMAPV2..V5 (>= 52 bytes),
    // the channel masks are already part of the header itself.
    let extra_masks = if header_size == 40 {
        match compression {
            BI_BITFIELDS => 12usize,
            BI_ALPHABITFIELDS => 16usize,
            _ => 0usize,
        }
    } else {
        0usize
    };
    let palette_entries = if bit_count <= 8 {
        if colors_used == 0 { 1usize << bit_count } else { colors_used as usize }
    } else if header_size == 40
        && compression != BI_BITFIELDS
        && compression != BI_ALPHABITFIELDS
        && colors_used > 0
    {
        // Only treat biClrUsed as an inline color table for >8bpp DIBs if the buffer actually
        // has room for both the palette and the full pixel array.
        let bpp = (bit_count / 8) as usize;
        let row_stride = ((width as usize).saturating_mul(bpp) + 3) & !3;
        let pixel_bytes = row_stride.saturating_mul(height as usize);
        let with_palette = header_size
            .saturating_add(extra_masks)
            .saturating_add((colors_used as usize).saturating_mul(4))
            .saturating_add(pixel_bytes);
        if with_palette <= dib.len() { colors_used as usize } else { 0usize }
    } else {
        0usize
    };
    let pixel_offset = header_size
        .checked_add(extra_masks)?
        .checked_add(palette_entries.checked_mul(4)?)?;
    if pixel_offset >= dib.len() {
        return None;
    }

    // Direct RGBA -> PNG conversion for 32bpp and 24bpp uncompressed DIBs.
    if matches!(bit_count, 24 | 32)
        && matches!(compression, BI_RGB | BI_BITFIELDS | BI_ALPHABITFIELDS)
        && let Some(png_bytes) = decode_dib_24_32_to_png(
            dib,
            header_size,
            pixel_offset,
            width,
            height,
            height_i32 < 0,
            bit_count,
            compression,
        )
    {
        return Some(RawImage { uti: "public.png".into(), bytes: png_bytes });
    }

    // General fallback: wrap with a valid 14-byte BITMAPFILEHEADER.
    let file_size = u32::try_from(14usize.checked_add(dib.len())?).ok()?;
    let bmp_pixel_offset = u32::try_from(14usize.checked_add(pixel_offset)?).ok()?;
    let mut bmp = Vec::with_capacity(file_size as usize);
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&file_size.to_le_bytes());
    bmp.extend_from_slice(&[0u8; 4]);
    bmp.extend_from_slice(&bmp_pixel_offset.to_le_bytes());
    bmp.extend_from_slice(dib);
    Some(RawImage { uti: "com.microsoft.bmp".into(), bytes: bmp })
}

#[allow(clippy::too_many_arguments)]
fn decode_dib_24_32_to_png(
    dib: &[u8],
    header_size: usize,
    pixel_offset: usize,
    width: u32,
    height: u32,
    top_down: bool,
    bit_count: u16,
    compression: u32,
) -> Option<Vec<u8>> {
    let w = width as usize;
    let h = height as usize;
    let bpp = (bit_count / 8) as usize;
    let row_stride = (w.checked_mul(bpp)? + 3) & !3;
    let needed = row_stride.checked_mul(h)?;
    let pixels = dib.get(pixel_offset..pixel_offset.checked_add(needed)?)?;

    let (r_mask, g_mask, b_mask, a_mask) = if bit_count == 32
        && (compression == BI_BITFIELDS || compression == BI_ALPHABITFIELDS)
    {
        let r = u32::from_le_bytes(dib.get(40..44)?.try_into().ok()?);
        let g = u32::from_le_bytes(dib.get(44..48)?.try_into().ok()?);
        let b = u32::from_le_bytes(dib.get(48..52)?.try_into().ok()?);
        let a = if header_size >= 56 || compression == BI_ALPHABITFIELDS {
            u32::from_le_bytes(dib.get(52..56)?.try_into().ok()?)
        } else {
            0
        };
        (r, g, b, a)
    } else {
        (0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000)
    };

    let mut rgba = vec![0u8; w.checked_mul(h)?.checked_mul(4)?];
    let mut any_nonzero_alpha = false;
    let has_alpha_channel = bit_count == 32 && a_mask != 0;

    for y in 0..h {
        let src_y = if top_down { y } else { h - 1 - y };
        let src_row = &pixels[src_y * row_stride..src_y * row_stride + w * bpp];
        let dst_row = &mut rgba[y * w * 4..(y + 1) * w * 4];
        if bit_count == 24 {
            for x in 0..w {
                let s = x * 3;
                let d = x * 4;
                dst_row[d] = src_row[s + 2];
                dst_row[d + 1] = src_row[s + 1];
                dst_row[d + 2] = src_row[s];
                dst_row[d + 3] = 255;
            }
        } else if compression == BI_RGB {
            for x in 0..w {
                let s = x * 4;
                let d = x * 4;
                let a = src_row[s + 3];
                if a != 0 {
                    any_nonzero_alpha = true;
                }
                dst_row[d] = src_row[s + 2];
                dst_row[d + 1] = src_row[s + 1];
                dst_row[d + 2] = src_row[s];
                dst_row[d + 3] = a;
            }
        } else {
            for x in 0..w {
                let s = x * 4;
                let d = x * 4;
                let px = u32::from_le_bytes([
                    src_row[s],
                    src_row[s + 1],
                    src_row[s + 2],
                    src_row[s + 3],
                ]);
                let a = if a_mask != 0 { extract_masked_channel(px, a_mask) } else { 255 };
                if a != 0 {
                    any_nonzero_alpha = true;
                }
                dst_row[d] = extract_masked_channel(px, r_mask);
                dst_row[d + 1] = extract_masked_channel(px, g_mask);
                dst_row[d + 2] = extract_masked_channel(px, b_mask);
                dst_row[d + 3] = a;
            }
        }
    }

    // Many Windows apps (Paint, Snipping Tool, GDI screen capture) write 32bpp XRGB DIBs
    // with alpha = 0 on every pixel. Treat all-zero alpha as opaque so pasted images stay visible.
    if has_alpha_channel && !any_nonzero_alpha {
        for chunk in rgba.chunks_exact_mut(4) {
            chunk[3] = 255;
        }
    }

    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().ok()?;
    writer.write_image_data(&rgba).ok()?;
    writer.finish().ok()?;
    Some(out)
}

fn extract_masked_channel(pixel: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let max_val = mask >> shift;
    let val = (pixel & mask) >> shift;
    if max_val == 255 {
        val as u8
    } else if max_val > 0 {
        ((u64::from(val) * 255 + u64::from(max_val) / 2) / u64::from(max_val)).min(255) as u8
    } else {
        0
    }
}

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
