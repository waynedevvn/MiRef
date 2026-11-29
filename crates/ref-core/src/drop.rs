//! External drag-and-drop and clipboard paste resolution (browser drags, local files, URLs, HTML).
use crate::i18n::tr;
use crate::{Core, Effect, arrange, library, media, ops, sync, theme};
use base64::Engine as _;
use ref_editor::{Command, Kind, Node};
use std::collections::HashSet;

/// One file payload collected by the shell from a file promise or local file path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DropFile {
    /// Original filename (with extension when known), no folder path.
    pub name: String,
    /// Raw file contents.
    pub bytes: Vec<u8>,
}

/// One raw image representation read from the OS pasteboard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawImage {
    /// Platform type identifier (e.g. `"com.compuserve.gif"`, `"public.png"`, `"public.tiff"`).
    pub uti: String,
    /// Raw encoded image bytes.
    pub bytes: Vec<u8>,
}

/// All representations the OS provided for one dragged or pasted item.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DropItem {
    /// Files received from `NSFilePromiseReceiver` (priority 1).
    pub promised_files: Vec<DropFile>,
    /// Raw image bytes from pasteboard image types (priority 2).
    pub images: Vec<RawImage>,
    /// Local files from `public.file-url` / `NSFilenamesPboardType` (priority 3a).
    pub local_files: Vec<DropFile>,
    /// Web URLs from `public.url` / `NSURLPboardType` (priority 3b).
    pub urls: Vec<String>,
    /// HTML fragments from `public.html` (priority 4).
    pub html: Vec<String>,
    /// Plain text from `public.utf8-plain-text` (priority 5).
    pub text: Option<String>,
}

/// Complete external drop or clipboard paste payload delivered by the shell in one event.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DropPayload {
    /// Items collected from the drag session or clipboard.
    pub items: Vec<DropItem>,
    /// Any shell-level file errors (dropped directory, file exceeding size cap, unreadable file).
    pub errors: Vec<String>,
    /// Screen-space drop point `[x, y]` for drags; `None` for clipboard paste.
    pub at: Option<[f64; 2]>,
    /// True when triggered by clipboard paste (`Cmd+V` / Edit -> Paste / Context menu Paste).
    pub from_paste: bool,
}

/// Reference to a media blob already prepared off-thread (`Core::prime_media`) and stored in `core.store`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedDropFile {
    /// Original filename (with extension when known), no folder path.
    pub name: String,
    /// Content hash (`blake3`, 64 lowercase hex characters) already stored in `core.store`.
    pub hash: String,
}

/// Drop or paste whose prepared media blobs live in `core.store` already (no bytes copied into wasm),
/// optionally combined with raw fallback files, URLs, HTML, or text.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PreparedDropPayload {
    /// Media files prepared off-thread and stored in `core.store`.
    pub files: Vec<PreparedDropFile>,
    /// Any files that were not prepared/stored (board files, unsupported/HEIC, worker fallback).
    pub fallback_files: Vec<DropFile>,
    /// Web URLs from `text/uri-list`.
    pub urls: Vec<String>,
    /// Optional HTML fragment from `text/html`.
    pub html: Option<String>,
    /// Optional plain text from `text/plain`.
    pub text: Option<String>,
    /// Screen-space drop point `[x, y]` for drags; `None` for clipboard paste.
    pub at: Option<[f64; 2]>,
    /// True when triggered by clipboard paste.
    pub from_paste: bool,
}

/// Classification of a candidate web or data URL.
#[derive(Clone, Debug, PartialEq)]
pub enum UrlKind {
    /// Hosted YouTube or Vimeo link normalized to its embed URL.
    Embed(String),
    /// Direct HTTP(S) media link to fetch via `Effect::Fetch`.
    DirectMedia {
        /// Validated `http://` or `https://` URL.
        url: String,
        /// Fallback item kind when content sniffing is inconclusive.
        hint_kind: Kind,
    },
    /// Inline `data:image/...;base64,...` image payload.
    DataImage(DropFile),
    /// Rejected scheme, credentials, or malformed URL.
    Invalid(String),
}

/// One media candidate extracted from an HTML fragment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HtmlMedia {
    /// Resolved `http://` or `https://` media URL.
    Url(String),
    /// Decoded `data:image/...;base64,...` payload.
    Data(DropFile),
}

/// One resolved action selected by representation priority for a drop or paste.
#[derive(Clone, Debug, PartialEq)]
pub enum ResolvedEntry {
    /// A `.pur` or `.mir` board file to import.
    Board(DropFile),
    /// A MiRef board share/invite link (`miref://…` or `https://…/b/…`) to open or join.
    ///
    /// Only resolved for tab-capable cores (`caps.tabs`); a single-board core keeps the legacy
    /// URL/media classification so an ordinary drop never replaces the open board.
    BoardLink(String),
    /// Local or raw media bytes to store and place, with the content hash and sniffed header already
    /// computed so the core neither re-hashes nor re-sniffs them.
    Media {
        /// Original file name and bytes.
        file: DropFile,
        /// Content hash (`blake3`, 64 lowercase hex characters).
        hash: String,
        /// Sniffed MIME type.
        mime: String,
        /// Orientation-corrected display width in pixels.
        width: f64,
        /// Orientation-corrected display height in pixels.
        height: f64,
    },
    /// Media a shell already stored under `hash` (its metadata was primed with `Core::prime_media`).
    MediaPrimed {
        /// Original file name.
        name: String,
        /// Content hash of the stored blob.
        hash: String,
    },
    /// A YouTube or Vimeo embed URL to place immediately.
    Embed(String),
    /// A remote HTTP(S) URL to fetch, with optional fallback URLs if the primary fails or is HTML.
    Fetch {
        /// Primary URL to fetch first.
        url: String,
        /// Hint kind derived from URL path.
        hint_kind: Kind,
        /// Lower-priority fallback URLs (e.g. HTML `<img src>` when `public.url` is an `<a href>`).
        fallbacks: Vec<String>,
        /// Thumbnail bytes the payload already had, placed if every URL fails (Google grid cards).
        local_fallback: Option<DropFile>,
    },
    /// Plain text / MiRef items JSON fallback (paste only).
    PasteText(String),
}

/// Output of resolving all representations in a [`DropPayload`] before mutating the board.
///
/// A desktop shell resolves the payload once off the UI thread (`resolve_drop`), stores the media
/// blobs itself, and sends the result back as [`Event::DropResolved`]: one resolution and one hash
/// pass, and no copy of a large file just to decide its route.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ResolvedDrop {
    /// Deduplicated entries chosen according to representation priority.
    pub entries: Vec<ResolvedEntry>,
    /// Errors collected when nothing valid could be extracted.
    pub errors: Vec<String>,
    /// Screen-space drop point `[x, y]` for drags (read only when `target` is `None`).
    pub at: Option<[f64; 2]>,
    /// World-space placement point captured when the drop was submitted, so a pan or a later
    /// positioned paste cannot move the items. `None`: use `at` / `Core::paste_at`.
    pub target: Option<[f64; 2]>,
    /// True when triggered by clipboard paste.
    pub from_paste: bool,
    /// Board the drop was submitted on. A result prepared for another board (the user switched or
    /// closed it while the worker ran) is discarded instead of landing on whatever board is open now.
    pub board: Option<String>,
}

impl ResolvedDrop {
    /// Take every raw media file out for off-thread storage, leaving a [`ResolvedEntry::MediaPrimed`]
    /// slot in its place so applying the drop keeps its order. Returns each file with the entry index
    /// it held: a file that cannot be stored is removed from `entries` by that index and reported.
    ///
    /// A mixed batch (an image next to a URL, a board file or an unreadable one) still gets its images
    /// hashed, written and dhashed off the UI thread.
    pub fn take_media(&mut self) -> Vec<(usize, ResolvedMedia)> {
        let mut media = Vec::new();
        for index in 0..self.entries.len() {
            let primed = {
                let ResolvedEntry::Media { file, hash, mime, width, height } = &mut self.entries[index] else {
                    continue;
                };
                let resolved = ResolvedMedia {
                    file: DropFile { name: file.name.clone(), bytes: std::mem::take(&mut file.bytes) },
                    hash: std::mem::take(hash),
                    mime: std::mem::take(mime),
                    width: *width,
                    height: *height,
                };
                let primed = ResolvedEntry::MediaPrimed {
                    name: resolved.file.name.clone(),
                    hash: resolved.hash.clone(),
                };
                media.push((index, resolved));
                primed
            };
            self.entries[index] = primed;
        }
        media
    }
}

/// Own a media file from a borrowed payload together with the hash and header the core would
/// otherwise compute twice.
fn resolved_media(file: DropFile) -> ResolvedEntry {
    let (mime, width, height) = library::sniff_mime_and_dims(&file.bytes);
    let hash = blake3::hash(&file.bytes).to_hex().to_string();
    ResolvedEntry::Media { file, hash, mime, width, height }
}

/// Priority rank for raw pasteboard image UTIs (lower is preferred).
fn raw_image_rank(uti: &str) -> u8 {
    match uti.to_ascii_lowercase().as_str() {
        "com.compuserve.gif" | "image/gif" => 0,
        "org.webmproject.webp" | "public.webp" | "image/webp" => 1,
        "public.png" | "image/png" => 2,
        "public.jpeg" | "public.jpg" | "image/jpeg" => 3,
        "public.tiff" | "image/tiff" => 4,
        "com.microsoft.bmp" | "image/bmp" => 5,
        _ => 6,
    }
}

fn synthetic_name_for_mime(mime: &str, uti: &str) -> String {
    let ext = match mime {
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/tiff" => "tiff",
        "image/bmp" => "bmp",
        "image/avif" => "avif",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        _ => match uti.to_ascii_lowercase().as_str() {
            "com.compuserve.gif" => "gif",
            "org.webmproject.webp" | "public.webp" => "webp",
            "public.jpeg" | "public.jpg" => "jpg",
            "public.tiff" => "tiff",
            _ => "png",
        },
    };
    format!("image.{ext}")
}

fn is_board_filename(name: &str) -> bool {
    matches!(
        name.rsplit('.').next().unwrap_or("").to_ascii_lowercase().as_str(),
        "pur" | "mir"
    )
}

fn is_supported_media_bytes(bytes: &[u8]) -> bool {
    let mime = library::sniff_mime_and_dims(bytes).0;
    library::is_supported_media_mime(&mime)
}

/// Pick the single highest-priority valid raw image from a pasteboard item's image representations.
pub fn pick_best_raw_image(images: &[RawImage]) -> Option<DropFile> {
    pick_best_raw_image_with_limit(images, library::MAX_MEDIA_FILE_BYTES)
}

fn pick_best_raw_image_with_limit(images: &[RawImage], max_file_bytes: u64) -> Option<DropFile> {
    let mut ranked: Vec<(u8, usize, &RawImage)> = images
        .iter()
        .enumerate()
        .filter(|(_, img)| !img.bytes.is_empty())
        .map(|(idx, img)| (raw_image_rank(&img.uti), idx, img))
        .collect();
    ranked.sort_by_key(|(rank, idx, _)| (*rank, *idx));
    for (_, _, img) in ranked {
        if (img.bytes.len() as u64) > max_file_bytes {
            return Some(DropFile {
                name: synthetic_name_for_mime("", &img.uti),
                bytes: img.bytes.clone(),
            });
        }
        let mime = library::sniff_mime_and_dims(&img.bytes).0;
        if library::is_supported_media_mime(&mime) {
            return Some(DropFile {
                name: synthetic_name_for_mime(&mime, &img.uti),
                bytes: img.bytes.clone(),
            });
        }
    }
    None
}

/// Infer a fallback [`Kind`] from a URL path extension when MIME sniffing is inconclusive.
/// Whether a URL's path names a media file (`.jpg`, `.png`, `.gif`, `.mp4`, …) rather than a page.
fn names_media_file(url: &str) -> bool {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let last = path.rsplit('/').next().unwrap_or("");
    let Some((_, ext)) = last.rsplit_once('.') else { return false };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "avif" | "bmp" | "tif" | "tiff" | "heic" | "svg" | "mp4" | "webm" | "mov" | "m4v"
    )
}

pub fn hint_kind_for_url(url: &str) -> Kind {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let ext = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "gif" => Kind::Gif,
        "mp4" | "webm" | "mov" | "m4v" => Kind::Video,
        _ => Kind::Image,
    }
}

/// Decode an inline `data:image/...;base64,...` URI into raw bytes.
pub fn decode_data_image(raw: &str) -> Option<DropFile> {
    let trimmed = raw.trim();
    let rest = trimmed.strip_prefix("data:").or_else(|| {
        trimmed.get(..5).filter(|p| p.eq_ignore_ascii_case("data:")).map(|_| &trimmed[5..])
    })?;
    let (meta, payload) = rest.split_once(',')?;
    let meta_lower = meta.to_ascii_lowercase();
    let is_base64 = meta_lower.split(';').any(|part| part.trim() == "base64");
    let declared_mime = meta_lower.split(';').next().unwrap_or("").trim();
    if !is_base64 || !declared_mime.starts_with("image/") {
        return None;
    }
    // Strip ASCII whitespace that browsers occasionally insert inside long data URIs.
    let compact: String = payload.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    if compact.is_empty() {
        return None;
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(compact.as_bytes())
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(compact.as_bytes()))
        .ok()?;
    let (sniffed, _, _) = library::sniff_mime_and_dims(&bytes);
    if !library::is_supported_image_mime(&sniffed) {
        return None;
    }
    Some(DropFile { name: synthetic_name_for_mime(&sniffed, ""), bytes })
}

/// Classify a candidate web URL into YouTube/Vimeo embed, direct media fetch, inline data image, or invalid.
pub fn classify_url(raw: &str) -> UrlKind {
    let trimmed = raw.trim();
    if trimmed.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("data:")) {
        return match decode_data_image(trimmed) {
            Some(file) => UrlKind::DataImage(file),
            None => UrlKind::Invalid(tr("Unsupported inline data image.").into_owned()),
        };
    }
    let url = match media::validate_http_url(trimmed) {
        Ok(valid) => valid,
        Err(msg) => return UrlKind::Invalid(msg),
    };
    if media::is_video_provider(&url) {
        return match media::provider_embed_url(&url) {
            Ok(Some(embed)) => UrlKind::Embed(embed),
            Ok(None) => UrlKind::DirectMedia { hint_kind: hint_kind_for_url(&url), url },
            Err(msg) => UrlKind::Invalid(msg),
        };
    }
    UrlKind::DirectMedia { hint_kind: hint_kind_for_url(&url), url }
}

/// Split a validated `http(s)://` URL into `(origin, path, suffix)` where `suffix` starts with `?` or `#`.
fn split_url_parts(url: &str) -> Option<(&str, &str, &str)> {
    let scheme_end = url.find("://")? + 3;
    let after_scheme = &url[scheme_end..];
    let auth_len = after_scheme.find(['/', '?', '#']).unwrap_or(after_scheme.len());
    let origin = &url[..scheme_end + auth_len];
    let rest = &after_scheme[auth_len..];
    let suffix_pos = rest.find(['?', '#']).unwrap_or(rest.len());
    let path = &rest[..suffix_pos];
    let suffix = &rest[suffix_pos..];
    Some((origin, path, suffix))
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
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

fn is_google_host(host: &str) -> bool {
    let lower = host.to_ascii_lowercase();
    let labels: Vec<&str> = lower.split('.').collect();
    let Some(pos) = labels.iter().position(|&l| l == "google") else { return false };
    let prefix_ok = pos == 0 || (pos == 1 && matches!(labels[0], "www" | "images" | "m"));
    let suffix_len = labels.len().saturating_sub(pos + 1);
    prefix_ok && (1..=2).contains(&suffix_len)
}

/// Unwrap a Google Images `/imgres?imgurl=...` redirect URL into its target full-resolution image URL.
pub fn unwrap_google_imgres(url: &str) -> Option<String> {
    google_imgres_targets(url).map(|(image, _)| image)
}

/// Full image (`imgurl`) and source page (`imgrefurl`) encoded in a Google Images `/imgres` URL.
fn google_imgres_targets(url: &str) -> Option<(String, Option<String>)> {
    let host = media::url_host(url)?;
    if !is_google_host(host) {
        return None;
    }
    let (_, path, suffix) = split_url_parts(url)?;
    if path != "/imgres" && !path.starts_with("/imgres/") {
        return None;
    }
    let query = suffix.strip_prefix('?')?.split('#').next().unwrap_or("");
    let image = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("imgurl="))
        .map(percent_decode)
        .and_then(|decoded| media::validate_http_url(&decoded).ok())?;
    let page = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("imgrefurl="))
        .map(percent_decode)
        .and_then(|decoded| media::validate_http_url(&decoded).ok());
    Some((image, page))
}

/// Google Images grid thumbnails are small `encrypted-tbn*.gstatic.com` renders, never the original.
fn is_google_thumbnail(url: &str) -> bool {
    let Some(host) = media::url_host(url) else { return false };
    let host = host.to_ascii_lowercase();
    host.starts_with("encrypted-tbn") && host.ends_with(".gstatic.com")
}

fn is_pinimg_host(host: &str) -> bool {
    let lower = host.to_ascii_lowercase();
    lower == "i.pinimg.com" || lower.ends_with(".pinimg.com")
}

/// Parse a Pinterest CDN resize path segment (`236x`, `474x`, `564x`, `736x`, `1200x`, `75x75_RS`, `60x60`)
/// and return its leading width in pixels.
fn pinimg_size_width(seg: &str) -> Option<u32> {
    let x_pos = seg.find(['x', 'X'])?;
    if x_pos == 0 {
        return None;
    }
    let width_part = &seg[..x_pos];
    if !width_part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let after_x = &seg[x_pos + 1..];
    let height_end = after_x.bytes().take_while(|b| b.is_ascii_digit()).count();
    let tail = &after_x[height_end..];
    if !tail.is_empty() && !tail.strip_prefix('_').is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric())) {
        return None;
    }
    width_part.parse::<u32>().ok().filter(|&w| w > 0)
}

fn expand_pinimg_url(url: &str) -> Option<Vec<String>> {
    let host = media::url_host(url)?;
    if !is_pinimg_host(host) {
        return None;
    }
    let (origin, path, suffix) = split_url_parts(url)?;
    let trimmed = path.strip_prefix('/')?;
    let (seg, rest) = trimmed.split_once('/')?;
    if rest.is_empty() || seg.eq_ignore_ascii_case("originals") {
        return None;
    }
    let width = pinimg_size_width(seg)?;
    let mut out = Vec::with_capacity(3);
    let originals = format!("{origin}/originals/{rest}{suffix}");
    let w736 = format!("{origin}/736x/{rest}{suffix}");
    out.push(originals);
    if width > 736 {
        out.push(url.to_owned());
        if !out.contains(&w736) {
            out.push(w736);
        }
    } else {
        if !out.contains(&w736) {
            out.push(w736);
        }
        if !out.iter().any(|u| u == url) {
            out.push(url.to_owned());
        }
    }
    Some(out)
}

fn is_artstation_cdn_host(host: &str) -> bool {
    let lower = host.to_ascii_lowercase();
    lower == "cdna.artstation.com"
        || lower == "cdnb.artstation.com"
        || lower == "cdn.artstation.com"
        || (lower.ends_with(".artstation.com") && lower.starts_with("cdn"))
}

fn is_artstation_timestamp(seg: &str) -> bool {
    seg.len() == 14 && seg.bytes().all(|b| b.is_ascii_digit())
}

fn build_artstation_url(origin: &str, prefix: &[&str], size: &str, file: &str, suffix: &str) -> String {
    if prefix.is_empty() {
        format!("{origin}/{size}/{file}{suffix}")
    } else {
        format!("{origin}/{}/{size}/{file}{suffix}", prefix.join("/"))
    }
}

fn expand_artstation_url(url: &str) -> Option<Vec<String>> {
    let host = media::url_host(url)?;
    if !is_artstation_cdn_host(host) {
        return None;
    }
    let (origin, path, suffix) = split_url_parts(url)?;
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if segs.len() < 2 {
        return None;
    }
    let size_idx = segs.len() - 2;
    let size = segs[size_idx];
    let file = segs[segs.len() - 1];
    let size_lower = size.to_ascii_lowercase();
    if !matches!(
        size_lower.as_str(),
        "4k" | "large" | "medium" | "small" | "smaller_square" | "micro_square"
    ) {
        return None;
    }
    let prefix = &segs[..size_idx];
    let mut out = Vec::new();
    let mut push_unique = |candidate: String| {
        if !out.contains(&candidate) {
            out.push(candidate);
        }
    };
    if size_lower == "4k" {
        push_unique(url.to_owned());
        push_unique(build_artstation_url(origin, prefix, "large", file, suffix));
    } else if size_lower == "large" {
        push_unique(build_artstation_url(origin, prefix, "4k", file, suffix));
        push_unique(url.to_owned());
    } else {
        let has_ts = size_idx >= 1 && is_artstation_timestamp(segs[size_idx - 1]);
        if has_ts {
            let no_ts = &segs[..size_idx - 1];
            push_unique(build_artstation_url(origin, no_ts, "4k", file, suffix));
            push_unique(build_artstation_url(origin, no_ts, "large", file, suffix));
        }
        push_unique(build_artstation_url(origin, prefix, "4k", file, suffix));
        push_unique(build_artstation_url(origin, prefix, "large", file, suffix));
        push_unique(url.to_owned());
    }
    Some(out)
}

/// Expand a direct media or image-redirect URL into an ordered list of preferred full-resolution URLs
/// and safe fallbacks (Google Images `imgres` unwrapping, Pinterest `i.pinimg.com` `/originals/` -> `/736x/`,
/// ArtStation `cdn*.artstation.com` `/4k/` -> `/large/`).
pub fn expand_high_res_urls(url: &str) -> Vec<String> {
    if let Some(unwrapped) = unwrap_google_imgres(url) {
        return expand_high_res_urls(&unwrapped);
    }
    if let Some(pinimg) = expand_pinimg_url(url) {
        return pinimg;
    }
    if let Some(artstation) = expand_artstation_url(url) {
        return artstation;
    }
    vec![url.to_owned()]
}

fn is_known_image_page(url: &str) -> bool {
    let Some(host) = media::url_host(url) else { return false };
    let lower = host.to_ascii_lowercase();
    let Some((_, path, _)) = split_url_parts(url) else { return false };
    let path_lower = path.to_ascii_lowercase();
    let is_pinterest = lower == "pin.it"
        || lower == "pinterest.com"
        || lower.ends_with(".pinterest.com")
        || lower.starts_with("pinterest.")
        || lower.contains(".pinterest.");
    if is_pinterest && (lower == "pin.it" || path_lower.starts_with("/pin/")) {
        return true;
    }
    let is_artstation_page = (lower == "artstation.com"
        || lower == "www.artstation.com"
        || (lower.ends_with(".artstation.com") && !is_artstation_cdn_host(&lower)))
        && (path_lower.starts_with("/artwork/") || path_lower.starts_with("/projects/"));
    is_artstation_page
}

/// Extract Open Graph (`og:image`) and Twitter card (`twitter:image`) image URLs from an HTML document,
/// resolved against `base_url` (or `<base href>`) in priority order.
pub fn extract_og_images(html: &str, base_url: Option<&str>) -> Vec<String> {
    let tags = parse_html_tags(html);
    let html_base = tags.iter().find_map(|tag| {
        (!tag.closing && tag.name == "base")
            .then(|| tag.attr("href").map(str::trim).filter(|s| !s.is_empty()))
            .flatten()
    });
    let base_url = base_url.or(html_base);
    let mut ranked: Vec<(u8, usize, String)> = Vec::new();
    for (idx, tag) in tags.iter().enumerate() {
        if tag.closing {
            continue;
        }
        let (priority, raw) = match tag.name.as_str() {
            "meta" => {
                let key = tag
                    .attr("property")
                    .or_else(|| tag.attr("name"))
                    .map(|s| s.trim().to_ascii_lowercase());
                let Some(key) = key else { continue };
                let priority = match key.as_str() {
                    "og:image:secure_url" => 0,
                    "og:image" | "og:image:url" => 1,
                    "twitter:image" | "twitter:image:src" => 2,
                    _ => continue,
                };
                let Some(content) = tag.attr("content").map(str::trim).filter(|s| !s.is_empty()) else {
                    continue;
                };
                (priority, content)
            }
            "link" => {
                let is_img_src = tag
                    .attr("rel")
                    .is_some_and(|r| r.split_ascii_whitespace().any(|tok| tok.eq_ignore_ascii_case("image_src")));
                if !is_img_src {
                    continue;
                }
                let Some(href) = tag.attr("href").map(str::trim).filter(|s| !s.is_empty()) else {
                    continue;
                };
                (3, href)
            }
            _ => continue,
        };
        if let Some(resolved) = resolve_relative_url(raw, base_url)
            && let Ok(valid) = media::validate_http_url(&resolved)
        {
            ranked.push((priority, idx, valid));
        }
    }
    ranked.sort_by_key(|(prio, idx, _)| (*prio, *idx));
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (_, _, url) in ranked {
        if seen.insert(url.clone()) {
            out.push(url);
        }
    }
    out
}

/// Unescape common HTML character references inside attribute values (`&amp;`, `&quot;`, numeric).
fn unescape_html_attr(raw: &str) -> String {
    if !raw.contains('&') {
        return raw.to_owned();
    }
    let mut out = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'&'
            && let Some(rel) = raw[i + 1..].find(';')
            && rel > 0
            && rel <= 12
        {
            let entity = &raw[i + 1..i + 1 + rel];
            let decoded = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    u32::from_str_radix(&entity[2..], 16).ok().and_then(char::from_u32)
                }
                _ if entity.starts_with('#') => entity[1..].parse::<u32>().ok().and_then(char::from_u32),
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push(ch);
                i += rel + 2;
                continue;
            }
        }
        let ch = raw[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Resolve a potentially relative or protocol-relative URL against an optional `http(s)://` base URL.
fn resolve_relative_url(raw: &str, base_url: Option<&str>) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("data:") {
        return Some(trimmed.to_owned());
    }
    if let Some(rest) = trimmed.strip_prefix("//") {
        let scheme = base_url
            .and_then(|b| b.split_once("://").map(|(s, _)| s))
            .filter(|s| s.eq_ignore_ascii_case("http") || s.eq_ignore_ascii_case("https"))
            .unwrap_or("https");
        return Some(format!("{scheme}://{rest}"));
    }
    let base = base_url.and_then(|b| media::validate_http_url(b).ok())?;
    let (scheme, after_scheme) = base.split_once("://")?;
    let authority = after_scheme.split(['/', '?', '#']).next()?;
    let origin = format!("{scheme}://{authority}");
    if trimmed.starts_with('/') {
        return Some(format!("{origin}{trimmed}"));
    }
    let base_path = after_scheme[authority.len()..].split(['?', '#']).next().unwrap_or("/");
    let dir = match base_path.rfind('/') {
        Some(pos) => &base_path[..=pos],
        None => "/",
    };
    Some(format!("{origin}{dir}{trimmed}"))
}

#[derive(Clone, Debug)]
struct SrcsetCandidate {
    url: String,
    width: Option<f64>,
    density: Option<f64>,
    order: usize,
}

/// Parse an HTML `srcset` attribute following the WHATWG srcset rules (preserving commas inside URLs)
/// and return the largest candidate URL.
pub fn pick_largest_srcset(srcset: &str) -> Option<String> {
    let candidates = parse_srcset(srcset);
    pick_best_candidate(&candidates)
}

fn parse_srcset(srcset: &str) -> Vec<SrcsetCandidate> {
    let bytes = srcset.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut out = Vec::new();
    while i < len {
        while i < len && (bytes[i].is_ascii_whitespace() || bytes[i] == b',') {
            i += 1;
        }
        if i >= len {
            break;
        }
        let url_start = i;
        while i < len && !bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let raw_url = &srcset[url_start..i];
        let mut trimmed_url = raw_url.trim_end_matches(',');
        let ended_with_comma = trimmed_url.len() < raw_url.len();
        if trimmed_url.is_empty() {
            continue;
        }
        // If a URL ends with a comma it had no descriptor (per HTML srcset spec).
        if ended_with_comma {
            out.push(SrcsetCandidate {
                url: trimmed_url.to_owned(),
                width: None,
                density: Some(1.0),
                order: out.len(),
            });
            continue;
        }
        // Skip whitespace before optional descriptor.
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let desc_start = i;
        let mut parens = 0u32;
        while i < len {
            match bytes[i] {
                b'(' => parens = parens.saturating_add(1),
                b')' => parens = parens.saturating_sub(1),
                b',' if parens == 0 => break,
                _ => {}
            }
            i += 1;
        }
        let desc = srcset[desc_start..i].trim();
        if i < len && bytes[i] == b',' {
            i += 1;
        }
        let (mut width, mut density) = (None, None);
        for token in desc.split_ascii_whitespace() {
            if let Some(w_str) = token.strip_suffix(['w', 'W'])
                && let Ok(w) = w_str.parse::<f64>()
                && w.is_finite()
                && w > 0.0
            {
                width = Some(w);
            } else if let Some(x_str) = token.strip_suffix(['x', 'X'])
                && let Ok(x) = x_str.parse::<f64>()
                && x.is_finite()
                && x > 0.0
            {
                density = Some(x);
            }
        }
        if width.is_none() && density.is_none() {
            density = Some(1.0);
        }
        trimmed_url = trimmed_url.trim();
        if !trimmed_url.is_empty() {
            out.push(SrcsetCandidate {
                url: trimmed_url.to_owned(),
                width,
                density,
                order: out.len(),
            });
        }
    }
    out
}

fn pick_best_candidate(candidates: &[SrcsetCandidate]) -> Option<String> {
    if candidates.is_empty() {
        return None;
    }
    if candidates.iter().any(|c| c.width.is_some()) {
        return candidates
            .iter()
            .filter_map(|c| c.width.map(|w| (w, c.order, &c.url)))
            .max_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)))
            .map(|(_, _, u)| u.clone());
    }
    candidates
        .iter()
        .max_by(|a, b| {
            a.density
                .unwrap_or(1.0)
                .total_cmp(&b.density.unwrap_or(1.0))
                .then(a.order.cmp(&b.order))
        })
        .map(|c| c.url.clone())
}

#[derive(Debug)]
struct HtmlTag {
    name: String,
    closing: bool,
    attrs: Vec<(String, String)>,
}

impl HtmlTag {
    fn attr(&self, key: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    }
}

fn parse_html_tags(html: &str) -> Vec<HtmlTag> {
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut tags = Vec::new();
    while i < len {
        let Some(rel) = html[i..].find('<') else { break };
        i += rel + 1;
        if i >= len {
            break;
        }
        if html[i..].starts_with("!--") {
            if let Some(end) = html[i + 3..].find("-->") {
                i = i + 3 + end + 3;
                continue;
            }
            break;
        }
        let closing = bytes[i] == b'/';
        if closing {
            i += 1;
        }
        let name_start = i;
        while i < len && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'-' | b'_')) {
            i += 1;
        }
        if i == name_start {
            continue;
        }
        let name = html[name_start..i].to_ascii_lowercase();
        let mut attrs = Vec::new();
        while i < len {
            while i < len && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= len || bytes[i] == b'>' {
                if i < len {
                    i += 1;
                }
                break;
            }
            if bytes[i] == b'/' {
                i += 1;
                continue;
            }
            let key_start = i;
            while i < len && !bytes[i].is_ascii_whitespace() && !matches!(bytes[i], b'=' | b'>' | b'/') {
                i += 1;
            }
            let key = html[key_start..i].to_ascii_lowercase();
            while i < len && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            let value = if i < len && bytes[i] == b'=' {
                i += 1;
                while i < len && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                if i < len && matches!(bytes[i], b'"' | b'\'') {
                    let quote = bytes[i];
                    i += 1;
                    let val_start = i;
                    while i < len && bytes[i] != quote {
                        i += 1;
                    }
                    let val = &html[val_start..i];
                    if i < len {
                        i += 1;
                    }
                    unescape_html_attr(val)
                } else {
                    let val_start = i;
                    while i < len && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                        i += 1;
                    }
                    unescape_html_attr(&html[val_start..i])
                }
            } else {
                String::new()
            };
            if !key.is_empty() {
                attrs.push((key, value));
            }
        }
        tags.push(HtmlTag { name, closing, attrs });
    }
    tags
}

fn push_html_candidate(raw: &str, base_url: Option<&str>, seen: &mut HashSet<String>, out: &mut Vec<HtmlMedia>) {
    let Some(resolved) = resolve_relative_url(raw, base_url) else { return };
    if resolved.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("data:")) {
        if let Some(file) = decode_data_image(&resolved) {
            let key = blake3::hash(&file.bytes).to_hex().to_string();
            if seen.insert(key) {
                out.push(HtmlMedia::Data(file));
            }
        }
        return;
    }
    if let Ok(valid) = media::validate_http_url(&resolved)
        && seen.insert(valid.clone())
    {
        out.push(HtmlMedia::Url(valid));
    }
}

fn collect_img_candidates(tag: &HtmlTag, out: &mut Vec<SrcsetCandidate>) {
    for srcset_attr in ["srcset", "data-srcset"] {
        if let Some(srcset) = tag.attr(srcset_attr).filter(|s| !s.trim().is_empty()) {
            for mut c in parse_srcset(srcset) {
                c.order = out.len();
                out.push(c);
            }
        }
    }
    let mut added_http = false;
    let mut data_fallback: Option<String> = None;
    for attr in ["data-original", "data-full-url", "data-src", "data-lazy-src", "src"] {
        if let Some(src) = tag.attr(attr).map(str::trim).filter(|s| !s.is_empty()) {
            if src.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("data:")) {
                if data_fallback.is_none() {
                    data_fallback = Some(src.to_owned());
                }
            } else {
                out.push(SrcsetCandidate {
                    url: src.to_owned(),
                    width: None,
                    density: Some(0.5),
                    order: out.len(),
                });
                added_http = true;
                break;
            }
        }
    }
    if !added_http && let Some(data_url) = data_fallback {
        out.push(SrcsetCandidate {
            url: data_url,
            width: None,
            density: Some(0.25),
            order: out.len(),
        });
    }
}

/// Extract deduplicated media candidates from an HTML fragment (`<picture>`, `<img>`, `<video>`, `<source>`).
/// For each `<img>` / `<picture>`, picks the largest entry from `srcset` when present, falling back to `src`.
pub fn extract_html_media(html: &str, base_url: Option<&str>) -> Vec<HtmlMedia> {
    let tags = parse_html_tags(html);
    let html_base = tags.iter().find_map(|tag| {
        (!tag.closing && tag.name == "base")
            .then(|| tag.attr("href").map(str::trim).filter(|s| !s.is_empty()))
            .flatten()
    });
    let base_url = base_url.or(html_base);
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut in_picture = false;
    let mut picture_candidates: Vec<SrcsetCandidate> = Vec::new();
    let mut in_video = false;
    let mut video_url: Option<String> = None;
    let mut video_poster: Option<String> = None;
    let mut in_google_imgres_anchor = false;

    for tag in &tags {
        match (tag.name.as_str(), tag.closing) {
            ("a", false) => {
                if let Some(href) = tag.attr("href").map(str::trim).filter(|s| !s.is_empty())
                    && let Some(resolved) = resolve_relative_url(href, base_url)
                    && let Some(unwrapped) = unwrap_google_imgres(&resolved)
                {
                    push_html_candidate(&unwrapped, base_url, &mut seen, &mut out);
                    in_google_imgres_anchor = true;
                }
            }
            ("a", true) => {
                in_google_imgres_anchor = false;
            }
            ("picture", false) => {
                in_picture = true;
                picture_candidates.clear();
            }
            ("picture", true) => {
                if !in_google_imgres_anchor
                    && let Some(best) = pick_best_candidate(&picture_candidates)
                {
                    push_html_candidate(&best, base_url, &mut seen, &mut out);
                }
                picture_candidates.clear();
                in_picture = false;
            }
            ("video", false) => {
                in_video = true;
                video_url = tag.attr("src").map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
                video_poster = tag.attr("poster").map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
            }
            ("video", true) => {
                if let Some(u) = video_url.take().or_else(|| video_poster.take()) {
                    push_html_candidate(&u, base_url, &mut seen, &mut out);
                }
                in_video = false;
            }
            ("source", false) => {
                if in_picture {
                    if let Some(srcset) = tag.attr("srcset").filter(|s| !s.trim().is_empty()) {
                        for mut c in parse_srcset(srcset) {
                            c.order = picture_candidates.len();
                            picture_candidates.push(c);
                        }
                    }
                } else if in_video && video_url.is_none() {
                    if let Some(src) = tag.attr("src").map(str::trim).filter(|s| !s.is_empty()) {
                        video_url = Some(src.to_owned());
                    }
                }
            }
            ("img", false) => {
                if in_google_imgres_anchor {
                    continue;
                }
                if in_picture {
                    collect_img_candidates(tag, &mut picture_candidates);
                } else {
                    let mut candidates = Vec::new();
                    collect_img_candidates(tag, &mut candidates);
                    if let Some(best) = pick_best_candidate(&candidates) {
                        push_html_candidate(&best, base_url, &mut seen, &mut out);
                    }
                }
            }
            _ => {}
        }
    }
    if in_picture && !in_google_imgres_anchor && let Some(best) = pick_best_candidate(&picture_candidates) {
        push_html_candidate(&best, base_url, &mut seen, &mut out);
    }
    if in_video && let Some(u) = video_url.take().or_else(|| video_poster.take()) {
        push_html_candidate(&u, base_url, &mut seen, &mut out);
    }
    out
}

/// Google result-card metadata: the full image behind an `imgres` anchor, its source page (for
/// `og:image`), and the gstatic/data thumbnail shown in the grid.
#[derive(Clone, Debug, PartialEq, Eq)]
struct GoogleAnchor {
    image: Option<String>,
    page: Option<String>,
    thumb: Option<String>,
}

fn push_unique_url(chain: &mut Vec<String>, url: String) {
    if !chain.contains(&url) {
        chain.push(url);
    }
}

fn google_anchors(fragments: &[String], base_url: Option<&str>) -> Vec<GoogleAnchor> {
    let mut out: Vec<GoogleAnchor> = Vec::new();
    for fragment in fragments {
        for anchor in google_anchors_in(fragment, base_url) {
            if !out.contains(&anchor) {
                out.push(anchor);
            }
        }
    }
    out
}

fn google_anchors_in(html: &str, base_url: Option<&str>) -> Vec<GoogleAnchor> {
    let tags = parse_html_tags(html);
    let html_base = tags.iter().find_map(|tag| {
        (!tag.closing && tag.name == "base")
            .then(|| tag.attr("href").map(str::trim).filter(|s| !s.is_empty()))
            .flatten()
    });
    let base_url = base_url.or(html_base);
    let mut out = Vec::new();
    let mut open: Option<(Option<String>, Option<String>)> = None;
    let mut thumb: Option<String> = None;
    for tag in &tags {
        match (tag.name.as_str(), tag.closing) {
            ("a", false) => {
                open = None;
                thumb = None;
                let Some(href) = tag.attr("href").map(str::trim).filter(|s| !s.is_empty()) else { continue };
                let Some(resolved) = resolve_relative_url(href, base_url) else { continue };
                if let Some((image, page)) = google_imgres_targets(&resolved) {
                    open = Some((Some(image), page));
                } else if media::validate_http_url(&resolved).is_ok() {
                    open = Some((None, Some(resolved)));
                }
            }
            ("a", true) => {
                if let Some((image, page)) = open.take()
                    && (image.is_some() || thumb.is_some())
                {
                    out.push(GoogleAnchor { image, page, thumb: thumb.take() });
                }
                thumb = None;
            }
            ("img", false) => {
                if open.is_some() && thumb.is_none() {
                    let mut candidates = Vec::new();
                    collect_img_candidates(tag, &mut candidates);
                    if let Some(best) = pick_best_candidate(&candidates)
                        && let Some(resolved) = resolve_relative_url(&best, base_url)
                        && !resolved.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("data:"))
                        && let Ok(valid) = media::validate_http_url(&resolved)
                    {
                        thumb = Some(valid);
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// Ordered fetch chain for one direct URL: the URL's own upgraded candidates first, then the Google
/// result's full image / source page / thumbnail, and finally the URL itself as a last resort.
fn direct_media_chain(
    url: &str,
    single: bool,
    html_fallback_urls: &[String],
    anchors: &[GoogleAnchor],
) -> (String, Vec<String>) {
    let mut chain = if single && is_google_thumbnail(url) && (!anchors.is_empty() || !html_fallback_urls.is_empty()) {
        // A grid thumbnail: take the imgres image and the anchor's page (og:image) first.
        let mut chain = Vec::new();
        for anchor in anchors {
            if let Some(image) = &anchor.image {
                for expanded in expand_high_res_urls(image) {
                    push_unique_url(&mut chain, expanded);
                }
            }
            if let Some(page) = &anchor.page {
                push_unique_url(&mut chain, page.clone());
            }
            if let Some(thumb) = &anchor.thumb {
                push_unique_url(&mut chain, thumb.clone());
            }
        }
        for fallback in html_fallback_urls {
            push_unique_url(&mut chain, fallback.clone());
        }
        chain
    } else if single && is_known_image_page(url) && !html_fallback_urls.is_empty() {
        // Dragging a linked pin/artwork card from Pinterest or ArtStation puts the
        // HTML page URL in public.url and the CDN <img> in HTML. Fetch the upgraded
        // CDN image first and keep the page URL as fallback (for og:image).
        html_fallback_urls.to_vec()
    } else if single
        && !names_media_file(url)
        && html_fallback_urls.iter().any(|u| !is_google_thumbnail(u))
    {
        // A linked image (Google's preview panel, a gallery card): the URL is the page and the
        // HTML <img> is the picture itself. Fetch the picture first; the page's og:image is often
        // a small square crop (Magnific/Freepik: 512×512) and stays a later fallback.
        let mut chain: Vec<String> = Vec::new();
        for candidate in html_fallback_urls.iter().filter(|u| !is_google_thumbnail(u)) {
            push_unique_url(&mut chain, candidate.clone());
        }
        push_unique_url(&mut chain, url.to_owned());
        for candidate in html_fallback_urls {
            push_unique_url(&mut chain, candidate.clone());
        }
        chain
    } else {
        let mut chain = expand_high_res_urls(url);
        if single {
            // imgres: after the image, try its source page (og:image) and the grid thumbnail.
            for anchor in anchors {
                let same_anchor = anchor.image.as_deref() == Some(url)
                    || anchor.image.as_ref().is_some_and(|image| {
                        expand_high_res_urls(image).iter().any(|candidate| chain.contains(candidate))
                    });
                if same_anchor {
                    if let Some(page) = &anchor.page {
                        push_unique_url(&mut chain, page.clone());
                    }
                    if let Some(thumb) = &anchor.thumb {
                        push_unique_url(&mut chain, thumb.clone());
                    }
                }
            }
            for fallback in html_fallback_urls {
                push_unique_url(&mut chain, fallback.clone());
            }
        }
        chain
    };
    // Keep the original URL as the final fallback, but never ahead of a larger candidate; an imgres
    // page is not an image and is already represented by its imgurl above.
    if unwrap_google_imgres(url).is_none() {
        push_unique_url(&mut chain, url.to_owned());
    }
    let first = if chain.is_empty() { url.to_owned() } else { chain.remove(0) };
    (first, chain)
}

/// Resolve all representations in `payload` according to priority without mutating board state:
/// 1. File promises (`promised_files`)
/// 2. Raw image data (`images`: GIF > WebP > PNG > JPEG > TIFF)
/// 3. Local files (`local_files` from `public.file-url` / `NSFilenamesPboardType`)
/// 4. Web URLs (`urls` from `public.url` / `NSURLPboardType`), with HTML `<img src>` as fetch fallback
/// 5. HTML (`html`: `<picture>`, `<img src>`, `srcset` largest, `<video>`)
/// 6. Plain text (`text`: single HTTP(S) URL, or paste text fallback when `from_paste`)
pub fn resolve_payload(payload: &DropPayload) -> ResolvedDrop {
    // No capabilities are known here: this is the desktop (tab-capable) entry point. A `Core` that
    // resolves through `handle`/`handle_prepared` gates board links on `caps.tabs` instead, so a
    // single-board web viewer keeps placing a MiRef URL as ordinary dropped media.
    resolve_payload_with_limit(payload, library::MAX_MEDIA_FILE_BYTES, true)
}

/// MiRef's own rich clipboard: the items payload text must win over its preview PNG.
fn miref_items_text(item: &DropItem) -> Option<&str> {
    item.text
        .as_deref()
        .filter(|text| text.trim_start().starts_with("miref-items:v2:"))
}

fn resolve_payload_with_limit(
    payload: &DropPayload,
    max_file_bytes: u64,
    board_links: bool,
) -> ResolvedDrop {
    let mut resolved = ResolvedDrop::default();
    let mut seen_urls: HashSet<String> = HashSet::new();
    let mut seen_hashes: HashSet<String> = HashSet::new();

    for item in &payload.items {
        // A MiRef copy carries the items payload as text plus a PNG preview; never import the preview.
        if payload.from_paste
            && let Some(text) = miref_items_text(item)
        {
            resolved.entries.push(ResolvedEntry::PasteText(text.to_owned()));
            continue;
        }
        // Priority 1: File promises.
        if !item.promised_files.is_empty() {
            let mut accepted = false;
            for file in &item.promised_files {
                if is_board_filename(&file.name) {
                    resolved.entries.push(ResolvedEntry::Board(file.clone()));
                    accepted = true;
                } else if let Err(msg) = library::validate_media_size_with_limit(file.bytes.len() as u64, max_file_bytes) {
                    resolved.errors.push(msg);
                    accepted = true;
                } else if is_supported_media_bytes(&file.bytes) {
                    let hash = blake3::hash(&file.bytes).to_hex().to_string();
                    if seen_hashes.insert(hash) {
                        resolved.entries.push(resolved_media(file.clone()));
                    }
                    accepted = true;
                }
            }
            if accepted {
                continue;
            }
        }

        // Pre-extract HTML media candidates (used both as fallback for public.url and as Priority 4).
        let base_url = item.urls.first().map(String::as_str);
        let anchors = google_anchors(&item.html, base_url);
        let mut html_media = Vec::new();
        for fragment in &item.html {
            html_media.extend(extract_html_media(fragment, base_url));
        }
        // A Google grid card often carries its gstatic thumbnail as raw pasteboard image data too;
        // keep those bytes as the last resort while the anchor gives a full-size candidate.
        let mut local_fallback: Option<DropFile> = None;
        let google_full_source = item.local_files.is_empty()
            && (item.urls.iter().any(|url| unwrap_google_imgres(url).is_some())
                || anchors.iter().any(|anchor| anchor.image.is_some())
                || (anchors.iter().any(|anchor| anchor.thumb.is_some())
                    && item.urls.iter().any(|url| is_google_thumbnail(url))));

        // Priority 2: Raw image data (single highest-priority valid format per item). A file on
        // disk beats it: the raw data next to a file is a preview (Finder icon, the screenshot
        // thumbnail's small TIFF), smaller and blurrier than the file itself.
        if let Some(img) = item.local_files.is_empty().then(|| pick_best_raw_image_with_limit(&item.images, max_file_bytes)).flatten() {
            if let Err(msg) = library::validate_media_size_with_limit(img.bytes.len() as u64, max_file_bytes) {
                resolved.errors.push(msg);
                continue;
            }
            if google_full_source {
                local_fallback = Some(img);
            } else {
                let hash = blake3::hash(&img.bytes).to_hex().to_string();
                if seen_hashes.insert(hash) {
                    resolved.entries.push(resolved_media(img));
                }
                continue;
            }
        }

        // Priority 3a: Local files (public.file-url / NSFilenamesPboardType).
        if !item.local_files.is_empty() {
            let mut accepted = false;
            for file in &item.local_files {
                if is_board_filename(&file.name) {
                    resolved.entries.push(ResolvedEntry::Board(file.clone()));
                    accepted = true;
                } else if let Err(msg) = library::validate_media_size_with_limit(file.bytes.len() as u64, max_file_bytes) {
                    resolved.errors.push(msg);
                    accepted = true;
                } else if is_supported_media_bytes(&file.bytes) {
                    let hash = blake3::hash(&file.bytes).to_hex().to_string();
                    if seen_hashes.insert(hash) {
                        resolved.entries.push(resolved_media(file.clone()));
                    }
                    accepted = true;
                } else {
                    resolved.errors.push(tr("Unsupported media format").into_owned());
                }
            }
            if accepted {
                continue;
            }
        }

        // Priority 3b: Web URLs (public.url / NSURLPboardType).
        if !item.urls.is_empty() {
            let mut html_fallback_urls: Vec<String> = Vec::new();
            for m in &html_media {
                if let HtmlMedia::Url(u) = m {
                    for expanded in expand_high_res_urls(u) {
                        if !html_fallback_urls.contains(&expanded) {
                            html_fallback_urls.push(expanded);
                        }
                    }
                }
            }
            let mut accepted = false;
            for raw_url in &item.urls {
                let trimmed_url = raw_url.trim();
                if board_links && !trimmed_url.contains(char::is_whitespace) && sync::parse_board_link(trimmed_url).is_ok() {
                    if seen_urls.insert(trimmed_url.to_owned()) {
                        resolved.entries.push(ResolvedEntry::BoardLink(trimmed_url.to_owned()));
                    }
                    accepted = true;
                    continue;
                }
                match classify_url(raw_url) {
                    UrlKind::Embed(embed) => {
                        if seen_urls.insert(embed.clone()) {
                            resolved.entries.push(ResolvedEntry::Embed(embed));
                        }
                        accepted = true;
                    }
                    UrlKind::DirectMedia { url, hint_kind } => {
                        let (primary, fallbacks) =
                            direct_media_chain(&url, item.urls.len() == 1, &html_fallback_urls, &anchors);
                        if seen_urls.insert(primary.clone()) {
                            let hint = if primary == url { hint_kind } else { hint_kind_for_url(&primary) };
                            resolved.entries.push(ResolvedEntry::Fetch {
                                url: primary,
                                hint_kind: hint,
                                fallbacks,
                                local_fallback: local_fallback.take(),
                            });
                        }
                        accepted = true;
                    }
                    UrlKind::DataImage(file) => {
                        let hash = blake3::hash(&file.bytes).to_hex().to_string();
                        if seen_hashes.insert(hash) {
                            resolved.entries.push(resolved_media(file));
                        }
                        accepted = true;
                    }
                    UrlKind::Invalid(msg) => {
                        // If public.url was an invalid/non-video provider page (e.g. youtube.com homepage)
                        // and HTML has a valid <img>, fall through to HTML below instead of erroring.
                        if html_media.is_empty() {
                            resolved.errors.push(msg);
                        }
                    }
                }
            }
            if accepted {
                continue;
            }
        }

        // Priority 4: HTML (<picture>, <img src>, srcset largest, <video>).
        if !html_media.is_empty() {
            let mut accepted = false;
            for candidate in html_media {
                match candidate {
                    HtmlMedia::Data(file) => {
                        let hash = blake3::hash(&file.bytes).to_hex().to_string();
                        if seen_hashes.insert(hash) {
                            resolved.entries.push(resolved_media(file));
                        }
                        accepted = true;
                    }
                    HtmlMedia::Url(raw_url) => match classify_url(&raw_url) {
                        UrlKind::Embed(embed) => {
                            if seen_urls.insert(embed.clone()) {
                                resolved.entries.push(ResolvedEntry::Embed(embed));
                            }
                            accepted = true;
                        }
                        UrlKind::DirectMedia { url, .. } => {
                            let mut chain = expand_high_res_urls(&url);
                            let primary = if chain.is_empty() { url } else { chain.remove(0) };
                            if seen_urls.insert(primary.clone()) {
                                let hint_kind = hint_kind_for_url(&primary);
                                resolved.entries.push(ResolvedEntry::Fetch {
                                    url: primary,
                                    hint_kind,
                                    fallbacks: chain,
                                    local_fallback: local_fallback.take(),
                                });
                            }
                            accepted = true;
                        }
                        UrlKind::DataImage(file) => {
                            let hash = blake3::hash(&file.bytes).to_hex().to_string();
                            if seen_hashes.insert(hash) {
                                resolved.entries.push(resolved_media(file));
                            }
                            accepted = true;
                        }
                        UrlKind::Invalid(msg) => resolved.errors.push(msg),
                    },
                }
            }
            if accepted {
                continue;
            }
        }

        // Priority 5: Plain text (single HTTP(S) URL on drag or paste; general text / MiRef items on paste).
        if let Some(raw_text) = item.text.as_deref() {
            let trimmed = raw_text.trim();
            if trimmed.is_empty() {
                continue;
            }
            if board_links && !trimmed.contains(char::is_whitespace) && sync::parse_board_link(trimmed).is_ok() {
                if seen_urls.insert(trimmed.to_owned()) {
                    resolved.entries.push(ResolvedEntry::BoardLink(trimmed.to_owned()));
                }
                continue;
            }
            let looks_http = trimmed.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("http://"))
                || trimmed.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("https://"));
            if looks_http && !trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
                match classify_url(trimmed) {
                    UrlKind::Embed(embed) => {
                        if seen_urls.insert(embed.clone()) {
                            resolved.entries.push(ResolvedEntry::Embed(embed));
                        }
                    }
                    UrlKind::DirectMedia { url, .. } => {
                        let mut chain = expand_high_res_urls(&url);
                        let primary = if chain.is_empty() { url } else { chain.remove(0) };
                        if seen_urls.insert(primary.clone()) {
                            let hint_kind = hint_kind_for_url(&primary);
                            resolved.entries.push(ResolvedEntry::Fetch {
                                url: primary,
                                hint_kind,
                                fallbacks: chain,
                                local_fallback: local_fallback.take(),
                            });
                        }
                    }
                    UrlKind::DataImage(file) => {
                        let hash = blake3::hash(&file.bytes).to_hex().to_string();
                        if seen_hashes.insert(hash) {
                            resolved.entries.push(resolved_media(file));
                        }
                    }
                    UrlKind::Invalid(msg) => {
                        if payload.from_paste {
                            resolved.entries.push(ResolvedEntry::PasteText(raw_text.to_owned()));
                        } else {
                            resolved.errors.push(msg);
                        }
                    }
                }
            } else if payload.from_paste {
                resolved.entries.push(ResolvedEntry::PasteText(raw_text.to_owned()));
            }
        }

        // No fetch could carry the deferred raw thumbnail (no usable URL): place it as usual.
        if let Some(file) = local_fallback.take() {
            let hash = blake3::hash(&file.bytes).to_hex().to_string();
            if seen_hashes.insert(hash) {
                resolved.entries.push(resolved_media(file));
            }
        }
    }

    resolved.errors.extend(payload.errors.iter().cloned());
    resolved
}

/// Owned version of [`resolve_payload_with_limit`] that moves file bytes without cloning and keeps
/// each file's sniffed `(mime, width, height)` and `blake3` hash so `store_blob` does neither twice.
fn resolve_owned_with_limit(
    payload: DropPayload,
    max_file_bytes: u64,
    seen_hashes: &mut HashSet<String>,
    board_links: bool,
) -> (Vec<ResolvedEntry>, Vec<String>) {
    let mut entries = Vec::new();
    let mut errors = Vec::new();
    let mut seen_urls: HashSet<String> = HashSet::new();

    let from_paste = payload.from_paste;
    for item in payload.items {
        // A MiRef copy carries the items payload as text plus a PNG preview; never import the preview.
        if from_paste
            && let Some(text) = miref_items_text(&item)
        {
            entries.push(ResolvedEntry::PasteText(text.to_owned()));
            continue;
        }
        if !item.promised_files.is_empty() {
            let mut accepted = false;
            for file in item.promised_files {
                if is_board_filename(&file.name) {
                    entries.push(ResolvedEntry::Board(file));
                    accepted = true;
                } else if let Err(msg) = library::validate_media_size_with_limit(file.bytes.len() as u64, max_file_bytes) {
                    errors.push(msg);
                    accepted = true;
                } else {
                    let (mime, width, height) = library::sniff_mime_and_dims(&file.bytes);
                    if library::is_supported_media_mime(&mime) {
                        let hash = blake3::hash(&file.bytes).to_hex().to_string();
                        if seen_hashes.insert(hash.clone()) {
                            entries.push(ResolvedEntry::Media { file, hash, mime, width, height });
                        }
                        accepted = true;
                    }
                }
            }
            if accepted {
                continue;
            }
        }

        let base_url = item.urls.first().map(String::as_str);
        let anchors = google_anchors(&item.html, base_url);
        let mut html_media = Vec::new();
        for fragment in &item.html {
            html_media.extend(extract_html_media(fragment, base_url));
        }
        // Keep a raw thumbnail as last resort while the Google anchor gives a full-size candidate.
        let mut local_fallback: Option<DropFile> = None;
        let google_full_source = item.local_files.is_empty()
            && (item.urls.iter().any(|url| unwrap_google_imgres(url).is_some())
                || anchors.iter().any(|anchor| anchor.image.is_some())
                || (anchors.iter().any(|anchor| anchor.thumb.is_some())
                    && item.urls.iter().any(|url| is_google_thumbnail(url))));

        // A file on disk beats the raw preview next to it (see the first resolver).
        if let Some(img) = item.local_files.is_empty().then(|| pick_best_raw_image_with_limit(&item.images, max_file_bytes)).flatten() {
            if let Err(msg) = library::validate_media_size_with_limit(img.bytes.len() as u64, max_file_bytes) {
                errors.push(msg);
                continue;
            }
            if google_full_source {
                local_fallback = Some(img);
            } else {
                let (mime, width, height) = library::sniff_mime_and_dims(&img.bytes);
                let hash = blake3::hash(&img.bytes).to_hex().to_string();
                if seen_hashes.insert(hash.clone()) {
                    entries.push(ResolvedEntry::Media { file: img, hash, mime, width, height });
                }
                continue;
            }
        }

        if !item.local_files.is_empty() {
            let mut accepted = false;
            for file in item.local_files {
                if is_board_filename(&file.name) {
                    entries.push(ResolvedEntry::Board(file));
                    accepted = true;
                } else if let Err(msg) = library::validate_media_size_with_limit(file.bytes.len() as u64, max_file_bytes) {
                    errors.push(msg);
                    accepted = true;
                } else {
                    let (mime, width, height) = library::sniff_mime_and_dims(&file.bytes);
                    if library::is_supported_media_mime(&mime) {
                        let hash = blake3::hash(&file.bytes).to_hex().to_string();
                        if seen_hashes.insert(hash.clone()) {
                            entries.push(ResolvedEntry::Media { file, hash, mime, width, height });
                        }
                        accepted = true;
                    } else {
                        errors.push(tr("Unsupported media format").into_owned());
                    }
                }
            }
            if accepted {
                continue;
            }
        }

        if !item.urls.is_empty() {
            let mut html_fallback_urls: Vec<String> = Vec::new();
            for m in &html_media {
                if let HtmlMedia::Url(u) = m {
                    for expanded in expand_high_res_urls(u) {
                        if !html_fallback_urls.contains(&expanded) {
                            html_fallback_urls.push(expanded);
                        }
                    }
                }
            }
            let mut accepted = false;
            for raw_url in &item.urls {
                let trimmed_url = raw_url.trim();
                if board_links && !trimmed_url.contains(char::is_whitespace) && sync::parse_board_link(trimmed_url).is_ok() {
                    if seen_urls.insert(trimmed_url.to_owned()) {
                        entries.push(ResolvedEntry::BoardLink(trimmed_url.to_owned()));
                    }
                    accepted = true;
                    continue;
                }
                match classify_url(raw_url) {
                    UrlKind::Embed(embed) => {
                        if seen_urls.insert(embed.clone()) {
                            entries.push(ResolvedEntry::Embed(embed));
                        }
                        accepted = true;
                    }
                    UrlKind::DirectMedia { url, hint_kind } => {
                        let (primary, fallbacks) =
                            direct_media_chain(&url, item.urls.len() == 1, &html_fallback_urls, &anchors);
                        if seen_urls.insert(primary.clone()) {
                            let hint = if primary == url { hint_kind } else { hint_kind_for_url(&primary) };
                            entries.push(ResolvedEntry::Fetch {
                                url: primary,
                                hint_kind: hint,
                                fallbacks,
                                local_fallback: local_fallback.take(),
                            });
                        }
                        accepted = true;
                    }
                    UrlKind::DataImage(file) => {
                        let (mime, width, height) = library::sniff_mime_and_dims(&file.bytes);
                        let hash = blake3::hash(&file.bytes).to_hex().to_string();
                        if seen_hashes.insert(hash.clone()) {
                            entries.push(ResolvedEntry::Media { file, hash, mime, width, height });
                        }
                        accepted = true;
                    }
                    UrlKind::Invalid(msg) => {
                        if html_media.is_empty() {
                            errors.push(msg);
                        }
                    }
                }
            }
            if accepted {
                continue;
            }
        }

        if !html_media.is_empty() {
            let mut accepted = false;
            for candidate in html_media {
                match candidate {
                    HtmlMedia::Data(file) => {
                        let (mime, width, height) = library::sniff_mime_and_dims(&file.bytes);
                        let hash = blake3::hash(&file.bytes).to_hex().to_string();
                        if seen_hashes.insert(hash.clone()) {
                            entries.push(ResolvedEntry::Media { file, hash, mime, width, height });
                        }
                        accepted = true;
                    }
                    HtmlMedia::Url(raw_url) => match classify_url(&raw_url) {
                        UrlKind::Embed(embed) => {
                            if seen_urls.insert(embed.clone()) {
                                entries.push(ResolvedEntry::Embed(embed));
                            }
                            accepted = true;
                        }
                        UrlKind::DirectMedia { url, .. } => {
                            let mut chain = expand_high_res_urls(&url);
                            let primary = if chain.is_empty() { url } else { chain.remove(0) };
                            if seen_urls.insert(primary.clone()) {
                                let hint_kind = hint_kind_for_url(&primary);
                                entries.push(ResolvedEntry::Fetch {
                                    url: primary,
                                    hint_kind,
                                    fallbacks: chain,
                                    local_fallback: local_fallback.take(),
                                });
                            }
                            accepted = true;
                        }
                        UrlKind::DataImage(file) => {
                            let (mime, width, height) = library::sniff_mime_and_dims(&file.bytes);
                            let hash = blake3::hash(&file.bytes).to_hex().to_string();
                            if seen_hashes.insert(hash.clone()) {
                                entries.push(ResolvedEntry::Media { file, hash, mime, width, height });
                            }
                            accepted = true;
                        }
                        UrlKind::Invalid(msg) => errors.push(msg),
                    },
                }
            }
            if accepted {
                continue;
            }
        }

        if let Some(raw_text) = item.text.as_deref() {
            let trimmed = raw_text.trim();
            if trimmed.is_empty() {
                continue;
            }
            if board_links && !trimmed.contains(char::is_whitespace) && sync::parse_board_link(trimmed).is_ok() {
                if seen_urls.insert(trimmed.to_owned()) {
                    entries.push(ResolvedEntry::BoardLink(trimmed.to_owned()));
                }
                continue;
            }
            let looks_http = trimmed.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("http://"))
                || trimmed.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("https://"));
            if looks_http && !trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
                match classify_url(trimmed) {
                    UrlKind::Embed(embed) => {
                        if seen_urls.insert(embed.clone()) {
                            entries.push(ResolvedEntry::Embed(embed));
                        }
                    }
                    UrlKind::DirectMedia { url, .. } => {
                        let mut chain = expand_high_res_urls(&url);
                        let primary = if chain.is_empty() { url } else { chain.remove(0) };
                        if seen_urls.insert(primary.clone()) {
                            let hint_kind = hint_kind_for_url(&primary);
                            entries.push(ResolvedEntry::Fetch {
                                url: primary,
                                hint_kind,
                                fallbacks: chain,
                                local_fallback: local_fallback.take(),
                            });
                        }
                    }
                    UrlKind::DataImage(file) => {
                        let (mime, width, height) = library::sniff_mime_and_dims(&file.bytes);
                        let hash = blake3::hash(&file.bytes).to_hex().to_string();
                        if seen_hashes.insert(hash.clone()) {
                            entries.push(ResolvedEntry::Media { file, hash, mime, width, height });
                        }
                    }
                    UrlKind::Invalid(msg) => {
                        if payload.from_paste {
                            entries.push(ResolvedEntry::PasteText(raw_text.to_owned()));
                        } else {
                            errors.push(msg);
                        }
                    }
                }
            } else if payload.from_paste {
                entries.push(ResolvedEntry::PasteText(raw_text.to_owned()));
            }
        }

        if let Some(file) = local_fallback.take() {
            let (mime, width, height) = library::sniff_mime_and_dims(&file.bytes);
            let hash = blake3::hash(&file.bytes).to_hex().to_string();
            if seen_hashes.insert(hash.clone()) {
                entries.push(ResolvedEntry::Media { file, hash, mime, width, height });
            }
        }
    }

    errors.extend(payload.errors);
    (entries, errors)
}

/// Apply one external drop or clipboard paste payload to `core`.
pub fn handle(core: &mut Core, payload: DropPayload) -> Vec<Effect> {
    let from_paste = payload.from_paste;
    let at = payload.at;
    let was_dragging = !from_paste && (core.media.dragging_files || core.media.drag_preview.is_some());
    if !from_paste {
        core.media.dragging_files = false;
        core.media.drag_preview = None;
    }
    let paste_target = if from_paste { core.paste_at.take() } else { None };

    if core.waiting_for_access() || core.modes.slideshow.is_some() {
        return if was_dragging { vec![Effect::View] } else { Vec::new() };
    }

    let max_files = core.media_limits.max_files;
    let incoming_files: usize = payload
        .items
        .iter()
        .map(|it| it.promised_files.len().max(it.local_files.len()).max(usize::from(!it.images.is_empty())))
        .sum();
    if incoming_files > max_files {
        let limit = max_files.to_string();
        let mut effects = vec![Effect::Error(crate::i18n::trf(
            "Too many files at once (max {limit}). Add larger batches in the desktop app.",
            &[("limit", &limit)],
        ))];
        if was_dragging {
            effects.push(Effect::View);
        }
        return effects;
    }

    let mut seen_hashes = HashSet::new();
    let (entries, errors) = resolve_owned_with_limit(
        payload,
        core.media_limits.max_file_bytes,
        &mut seen_hashes,
        core.caps.tabs,
    );
    apply_resolved_drop(core, entries, errors, at, paste_target, None, was_dragging, from_paste)
}

/// Apply a drop or paste whose media blobs were prepared off-thread (`Core::prime_media`) and stored
/// in `core.store`, avoiding copying bytes into wasm memory or re-hashing on the main thread.
pub fn handle_prepared(core: &mut Core, payload: PreparedDropPayload) -> Vec<Effect> {
    let from_paste = payload.from_paste;
    let at = payload.at;
    let was_dragging = !from_paste && (core.media.dragging_files || core.media.drag_preview.is_some());
    if !from_paste {
        core.media.dragging_files = false;
        core.media.drag_preview = None;
    }
    let paste_target = if from_paste { core.paste_at.take() } else { None };

    if core.waiting_for_access() || core.modes.slideshow.is_some() {
        return if was_dragging { vec![Effect::View] } else { Vec::new() };
    }

    let max_files = core.media_limits.max_files;
    let incoming_files = payload.files.len() + payload.fallback_files.len();
    if incoming_files > max_files {
        let limit = max_files.to_string();
        let mut effects = vec![Effect::Error(crate::i18n::trf(
            "Too many files at once (max {limit}). Add larger batches in the desktop app.",
            &[("limit", &limit)],
        ))];
        if was_dragging {
            effects.push(Effect::View);
        }
        return effects;
    }

    let mut seen_hashes = HashSet::new();
    let mut entries = Vec::with_capacity(payload.files.len());
    for f in payload.files {
        if seen_hashes.insert(f.hash.clone()) {
            entries.push(ResolvedEntry::MediaPrimed { name: f.name, hash: f.hash });
        }
    }
    let has_fallback_or_meta = !payload.fallback_files.is_empty()
        || !payload.urls.is_empty()
        || payload.html.is_some()
        || payload.text.is_some();
    let errors = if has_fallback_or_meta && entries.is_empty() || !payload.fallback_files.is_empty() {
        let rest = DropPayload {
            items: vec![DropItem {
                local_files: payload.fallback_files,
                urls: if entries.is_empty() { payload.urls } else { Vec::new() },
                html: if entries.is_empty() { payload.html.into_iter().collect() } else { Vec::new() },
                text: if entries.is_empty() { payload.text } else { None },
                ..Default::default()
            }],
            errors: Vec::new(),
            at,
            from_paste,
        };
        let (more, errs) =
            resolve_owned_with_limit(rest, core.media_limits.max_file_bytes, &mut seen_hashes, core.caps.tabs);
        entries.extend(more);
        errs
    } else {
        Vec::new()
    };

    apply_resolved_drop(core, entries, errors, at, paste_target, None, was_dragging, from_paste)
}

/// One media file of a drop that resolved to plain bytes, with its hash and sniffed header.
#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedMedia {
    /// Original file name and bytes.
    pub file: DropFile,
    /// Content hash (`blake3`, 64 lowercase hex characters).
    pub hash: String,
    /// Sniffed MIME type.
    pub mime: String,
    /// Orientation-corrected display width in pixels.
    pub width: f64,
    /// Orientation-corrected display height in pixels.
    pub height: f64,
}

/// Resolve a drop payload with the normal priorities, consuming it so a large file is never cloned.
///
/// A desktop shell runs this on a worker thread, stores the media blobs itself and sends the result
/// back as [`Event::DropResolved`]: one resolution and one hash pass, and no copy into a second buffer.
pub fn resolve_drop(payload: DropPayload, max_file_bytes: u64) -> ResolvedDrop {
    let (at, from_paste) = (payload.at, payload.from_paste);
    let mut seen_hashes = HashSet::new();
    // The desktop worker resolves for a tab-capable shell; `handle_resolved` routes the entries.
    let (entries, errors) = resolve_owned_with_limit(payload, max_file_bytes, &mut seen_hashes, true);
    ResolvedDrop { entries, errors, at, target: None, from_paste, board: None }
}

/// Apply a drop already resolved off-thread (see [`ResolvedDrop`]).
pub fn handle_resolved(core: &mut Core, drop: ResolvedDrop) -> Vec<Effect> {
    let ResolvedDrop { entries, errors, at, target, from_paste, board } = drop;
    // The worker ran for the board the user dropped on. If that board is gone (switched, closed,
    // library switched), its blobs say nothing about the board open now: drop the late result.
    if let Some(board) = board.as_deref()
        && core.board_id.as_deref() != Some(board)
    {
        return Vec::new();
    }
    let was_dragging = !from_paste && (core.media.dragging_files || core.media.drag_preview.is_some());
    if !from_paste {
        core.media.dragging_files = false;
        core.media.drag_preview = None;
    }
    // A captured world point is immune to a pan or a second positioned paste while the worker ran.
    let paste_target = if target.is_some() { None } else if from_paste { core.paste_at.take() } else { None };
    if core.waiting_for_access() || core.modes.slideshow.is_some() {
        return if was_dragging { vec![Effect::View] } else { Vec::new() };
    }
    apply_resolved_drop(core, entries, errors, at, paste_target, target, was_dragging, from_paste)
}

/// Whether a drop or paste submitted right now will be written: a board is open and editable, and no
/// access check or slideshow holds it. Shells check this before scheduling off-thread blob storage, so
/// a view-only board never receives files it cannot reference.
pub fn accepts_drop(core: &Core) -> bool {
    core.board.is_some()
        && !core.waiting_for_access()
        && core.modes.slideshow.is_none()
        && !sync::read_only(core)
}

/// Resolve where a drop or paste submitted now will land, in world space.
///
/// A drag uses the point under `at`; a paste uses the pending positioned-paste point and consumes it
/// now, so a later pan or a second positioned paste cannot move the items while their blobs are
/// prepared. Falls back to the viewport centre.
pub fn drop_target(core: &mut Core, at: Option<[f64; 2]>, from_paste: bool) -> [f64; 2] {
    if from_paste {
        if let Some(pt) = core.paste_at.take() {
            return pt;
        }
    } else if let Some(screen) = at {
        return core.camera.to_world(screen);
    }
    core.camera.to_world(core.viewport_center())
}

fn apply_resolved_drop(
    core: &mut Core,
    entries: Vec<ResolvedEntry>,
    errors: Vec<String>,
    at: Option<[f64; 2]>,
    paste_target: Option<[f64; 2]>,
    world: Option<[f64; 2]>,
    was_dragging: bool,
    from_paste: bool,
) -> Vec<Effect> {
    if entries.is_empty() {
        // Every file in the batch can fail and be removed before this point (a full disk, an
        // unreadable file): report all of it, not just the first, or the rest is silently swallowed.
        let mut effects: Vec<Effect> = errors.into_iter().map(Effect::Error).collect();
        if was_dragging {
            effects.push(Effect::View);
        }
        return effects;
    }

    let max_files = core.media_limits.max_files;
    let resolved_media_count = entries
        .iter()
        .filter(|e| matches!(e, ResolvedEntry::Media { .. } | ResolvedEntry::MediaPrimed { .. } | ResolvedEntry::Fetch { .. }))
        .count();
    if resolved_media_count > max_files {
        let limit = max_files.to_string();
        let mut effects = vec![Effect::Error(crate::i18n::trf(
            "Too many files at once (max {limit}). Add larger batches in the desktop app.",
            &[("limit", &limit)],
        ))];
        if was_dragging {
            effects.push(Effect::View);
        }
        return effects;
    }

    // Paste-only text fallback (MiRef clipboard JSON or plain text note).
    if from_paste
        && entries.len() == 1
        && let ResolvedEntry::PasteText(text) = &entries[0]
    {
        // A prepared paste consumed the positioned point at input time; hand it back for the text.
        core.paste_at = paste_target.or(world);
        let mut effects: Vec<Effect> = errors.into_iter().map(Effect::Error).collect();
        effects.extend(ops::paste(core, text));
        return effects;
    }

    // Board files (`.pur`, `.mir`) and share/invite links are navigation entries: they replace or
    // join a board instead of adding items, so they take precedence over the rest of the batch and
    // are emitted in input order (a mixed board-file + invitation drop must not lose either). The
    // rest of the batch (an unreadable file next to the board document) is still reported.
    if entries
        .iter()
        .any(|e| matches!(e, ResolvedEntry::Board(_) | ResolvedEntry::BoardLink(_)))
    {
        let mut effects: Vec<Effect> = errors.into_iter().map(Effect::Error).collect();
        let mut opened_legacy = false;
        for entry in entries {
            match entry {
                ResolvedEntry::Board(file) if core.caps.tabs && core.caps.library => {
                    effects.push(Effect::OpenIntent(crate::OpenIntent {
                        source: crate::OpenSource::BoardFile { name: file.name, bytes: file.bytes },
                        disposition: crate::OpenDisposition::Default,
                    }));
                }
                ResolvedEntry::BoardLink(link) if core.caps.tabs => {
                    effects.push(Effect::OpenIntent(crate::OpenIntent {
                        source: crate::OpenSource::Link(link),
                        disposition: crate::OpenDisposition::Default,
                    }));
                }
                // A single-board core opens the first navigation entry directly, as it always did:
                // there is no second destination to choose from.
                ResolvedEntry::Board(file) if !opened_legacy => {
                    opened_legacy = true;
                    effects.extend(library::file(core, "drop", &file.name, file.bytes));
                }
                ResolvedEntry::BoardLink(link) if !opened_legacy => {
                    opened_legacy = true;
                    effects.extend(sync::open_link(core, &link));
                }
                _ => {}
            }
        }
        if was_dragging && !effects.contains(&Effect::View) {
            effects.push(Effect::View);
        }
        return effects;
    }

    // Check board state and write permissions.
    if core.board.is_some() {
        if sync::read_only(core) {
            let mut effects = vec![Effect::Error(tr("You have view access to this board.").into_owned())];
            if was_dragging {
                effects.push(Effect::View);
            }
            return effects;
        }
    } else if from_paste {
        return vec![Effect::Error(tr("Open a board before adding media.").into_owned())];
    }

    // Errors from this batch (unreadable files, unsupported formats, blobs that could not be saved)
    // are reported even when the rest of the batch applies: the user must see them.
    let mut effects: Vec<Effect> = errors.iter().map(|err| Effect::Error(err.clone())).collect();
    let created_board = if core.board.is_none() {
        match library::create_empty_and_open(core) {
            Ok(open_fx) => {
                effects.extend(open_fx);
                true
            }
            Err(err) => {
                let mut fx = vec![Effect::Error(err.to_string())];
                if was_dragging {
                    fx.push(Effect::View);
                }
                return fx;
            }
        }
    } else {
        false
    };

    let target = if created_board {
        core.camera.to_world(core.viewport_center())
    } else if let Some(world) = world {
        world
    } else if let Some(screen) = at {
        core.camera.to_world(screen)
    } else if let Some(pt) = paste_target {
        pt
    } else {
        core.camera.to_world(core.viewport_center())
    };

    let mut sync_nodes: Vec<Node> = Vec::new();
    let mut existing_dup: Option<String> = None;
    let mut fetches: Vec<(String, Kind, Vec<String>, Option<DropFile>)> = Vec::new();
    let mut stored_any_asset = false;
    let mut base_z = core
        .board
        .as_ref()
        .map(|b| b.items().iter().map(|n| n.z).fold(0.0f64, f64::max))
        .unwrap_or(0.0);

    fn push_asset_item(
        core: &mut Core,
        sync_nodes: &mut Vec<Node>,
        existing_dup: &mut Option<String>,
        base_z: &mut f64,
        stored_any_asset: &mut bool,
        name: String,
        asset: crate::library::Asset,
    ) {
        *stored_any_asset = true;
        let kind = if asset.mime == "image/gif" {
            Kind::Gif
        } else if asset.mime.starts_with("video/") {
            Kind::Video
        } else {
            Kind::Image
        };
        if existing_dup.is_none() {
            *existing_dup = crate::dedup::find_existing_match(
                core,
                &asset.id,
                asset.dhash,
                matches!(kind, Kind::Image | Kind::Gif),
            );
        }
        let board = core.board.as_mut().unwrap();
        *base_z += 1.0;
        let mut item = library::item(&board.new_id(), kind, 0.0, 0.0);
        item.width = asset.width;
        item.height = asset.height;
        item.name = name;
        item.asset = Some(asset.id);
        item.z = *base_z;
        sync_nodes.push(item);
    }

    for entry in entries {
        match entry {
            ResolvedEntry::Media { file, hash, mime, width, height } => {
                if let Err(msg) = library::validate_media_size_for(core, file.bytes.len() as u64) {
                    effects.push(Effect::Error(msg));
                    continue;
                }
                if !library::is_supported_media_mime(&mime) {
                    effects.push(Effect::Error(tr("Unsupported media format").into_owned()));
                    continue;
                }
                if library::is_supported_image_mime(&mime)
                    && let Err(msg) = library::validate_image_pixels_for(core, width, height)
                {
                    effects.push(Effect::Error(msg));
                    continue;
                }
                match library::store_blob_precomputed(core, &file.name, &file.bytes, hash, mime, width, height, false) {
                    Ok(asset) => push_asset_item(
                        core, &mut sync_nodes, &mut existing_dup, &mut base_z, &mut stored_any_asset, file.name, asset,
                    ),
                    Err(err) => effects.push(Effect::Error(err.to_string())),
                }
            }
            ResolvedEntry::MediaPrimed { name, hash } => {
                match library::store_primed_blob(core, &name, &hash, false) {
                    Ok(asset) => push_asset_item(
                        core, &mut sync_nodes, &mut existing_dup, &mut base_z, &mut stored_any_asset, name, asset,
                    ),
                    Err(msg) => effects.push(Effect::Error(msg)),
                }
            }
            ResolvedEntry::Embed(embed_url) => {
                let board = core.board.as_mut().unwrap();
                base_z += 1.0;
                let mut node = media::make_embed_node(&board.new_id(), &embed_url, target);
                node.z = base_z;
                sync_nodes.push(node);
            }
            ResolvedEntry::Fetch { url, hint_kind, fallbacks, local_fallback } => {
                fetches.push((url, hint_kind, fallbacks, local_fallback));
            }
            ResolvedEntry::Board(_) | ResolvedEntry::BoardLink(_) | ResolvedEntry::PasteText(_) => {}
        }
    }

    if stored_any_asset
        && let Err(err) = library::flush_assets(core)
    {
        effects.push(Effect::Error(err.to_string()));
    }

    let mut placed_ids: Vec<String> = Vec::new();
    if !sync_nodes.is_empty() {
        // One screen-size rule for every image in this drop; batches share one factor.
        let sizes: Vec<(f64, f64)> = sync_nodes
            .iter()
            .filter(|n| matches!(n.kind, Kind::Image | Kind::Gif | Kind::Video) && n.asset.is_some())
            .map(|n| media::native_media_size(core, n))
            .collect();
        let scale = media::placement_scale(core, &sizes);
        for node in &mut sync_nodes {
            media::scale_media_node(core, node, scale);
        }
        let gap = f64::from(theme::ARRANGE_GAP) / core.camera.zoom.max(1e-6);
        arrange::pack_centered(&mut sync_nodes, target, gap);
        let board = core.board.as_mut().unwrap();
        match board.commit(Command::Put { items: sync_nodes }) {
            Ok(change) => {
                core.library.dirty = true;
                placed_ids = change.changed.clone();
                core.selection = change.changed.clone();
                effects.push(Effect::Items { changed: change.changed, deleted: change.deleted });
                effects.push(Effect::Selection);
                crate::dedup::warn_if_duplicate(core, existing_dup, &mut effects);
            }
            Err(err) => effects.push(Effect::Error(err.to_string())),
        }
    }

    if !fetches.is_empty() {
        let use_batch = fetches.len() > 1 || !placed_ids.is_empty();
        let batch_id = if use_batch {
            Some(media::begin_drop_batch(core, target, placed_ids))
        } else {
            None
        };
        for (url, hint_kind, fallbacks, local_fallback) in fetches {
            match media::request_url_with_fallback(
                core,
                &url,
                hint_kind,
                Some(target),
                fallbacks,
                batch_id,
                local_fallback,
            ) {
                Ok(fx) => effects.extend(fx),
                Err(msg) => effects.push(Effect::Error(msg)),
            }
        }
    }

    if was_dragging && !effects.contains(&Effect::View) {
        effects.push(Effect::View);
    }
    effects
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Event;
    use crate::library::tests::setup;

    fn tiny_png(w: u32, h: u32, color: [u8; 4]) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(w, h, image::Rgba(color));
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    #[test]
    fn a_worker_resolves_plain_media_and_hands_back_everything_else() {
        let file = |name: &str, color: u8| DropFile { name: name.into(), bytes: tiny_png(4, 3, [color, 0, 0, 255]) };
        let payload = |items: Vec<DropItem>| DropPayload { items, errors: Vec::new(), at: None, from_paste: false };
        let plain = payload(vec![
            DropItem { local_files: vec![file("a.png", 1), file("dup.png", 1)], ..Default::default() },
            DropItem { local_files: vec![file("b.png", 2)], ..Default::default() },
        ]);
        let mut plain = resolve_drop(plain, 1 << 20);
        let media = plain.take_media();
        assert_eq!(media.len(), 2, "identical bytes collapse to one entry");
        assert_eq!((media[0].1.mime.as_str(), media[0].1.width, media[0].1.height), ("image/png", 4., 3.));
        assert_eq!(media[0].1.hash, blake3::hash(&media[0].1.file.bytes).to_hex().to_string());
        // The taken slots stay `MediaPrimed` in place, so applying keeps the drop's order.
        assert_eq!(
            plain.entries,
            vec![
                ResolvedEntry::MediaPrimed { name: "a.png".into(), hash: media[0].1.hash.clone() },
                ResolvedEntry::MediaPrimed { name: "b.png".into(), hash: media[1].1.hash.clone() },
            ],
        );

        // Every other route comes back resolved: the core applies these entries without a second
        // resolution or hash pass, and the payload is never kept around as a second copy.
        let board = payload(vec![DropItem { local_files: vec![DropFile { name: "x.mir".into(), bytes: vec![1] }], ..Default::default() }]);
        let mut board = resolve_drop(board, 1 << 20);
        assert!(board.take_media().is_empty());
        assert!(matches!(&board.entries[..], [ResolvedEntry::Board(f)] if f.name == "x.mir"));
        let url = payload(vec![DropItem { urls: vec!["https://example.com/a.png".into()], ..Default::default() }]);
        let url = resolve_drop(url, 1 << 20);
        assert!(matches!(&url.entries[..], [ResolvedEntry::Fetch { .. }]));
        let too_big = payload(vec![DropItem { local_files: vec![file("a.png", 1)], ..Default::default() }]);
        let too_big = resolve_drop(too_big, 10);
        assert!(too_big.entries.is_empty() && too_big.errors.len() == 1);
        let mut shell_error = payload(vec![DropItem { local_files: vec![file("a.png", 1)], ..Default::default() }]);
        shell_error.errors.push("unreadable".into());
        let shell_error = resolve_drop(shell_error, 1 << 20);
        assert_eq!(shell_error.errors, ["unreadable"]);
    }

    #[test]
    fn a_mixed_batch_hands_its_images_to_the_worker_and_keeps_the_rest_in_order() {
        let file = |name: &str, color: u8| DropFile { name: name.into(), bytes: tiny_png(4, 3, [color, 0, 0, 255]) };
        let mut resolved = resolve_drop(
            DropPayload {
                items: vec![
                    DropItem { local_files: vec![file("a.png", 1)], ..Default::default() },
                    DropItem { urls: vec!["https://example.com/x.png".into()], ..Default::default() },
                    DropItem {
                        local_files: vec![file("b.png", 2), DropFile { name: "notes.txt".into(), bytes: b"not media".to_vec() }],
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
            1 << 20,
        );
        // Both images are taken for off-thread storage even though the batch also holds a URL and an
        // unreadable file, and their slots keep the drop's order.
        let media = resolved.take_media();
        assert_eq!(media.iter().map(|(index, _)| *index).collect::<Vec<_>>(), [0, 2]);
        assert!(matches!(&resolved.entries[0], ResolvedEntry::MediaPrimed { name, .. } if name == "a.png"));
        assert!(matches!(&resolved.entries[1], ResolvedEntry::Fetch { .. }));
        assert!(matches!(&resolved.entries[2], ResolvedEntry::MediaPrimed { name, .. } if name == "b.png"));
        assert_eq!(resolved.errors, ["Unsupported media format"]);
    }

    #[test]
    fn a_drop_whose_files_all_failed_reports_every_error() {
        let (mut core, _, _) = setup();
        library::create(&mut core, "Errors", "");
        let board = core.board_id().unwrap().to_owned();
        let st = core.ui_state(false, false);
        // A batch where an unsupported file was reported by resolution and the only media file could
        // not be stored: its slot was removed, so nothing is left to place. Both messages must reach
        // the user, not just the first.
        let effects = core.dispatch(
            Event::DropResolved(ResolvedDrop {
                entries: Vec::new(),
                errors: vec!["Unsupported media format".into(), "Could not save file: disk full".into()],
                board: Some(board),
                ..Default::default()
            }),
            &st,
        );
        let messages: Vec<&str> = effects
            .iter()
            .filter_map(|e| match e { Effect::Error(m) => Some(m.as_str()), _ => None })
            .collect();
        assert_eq!(messages, ["Unsupported media format", "Could not save file: disk full"]);
    }

    #[test]
    fn a_text_paste_still_reports_the_file_that_failed_with_it() {
        let (mut core, _, _) = setup();
        library::create(&mut core, "Paste", "");
        let board = core.board_id().unwrap().to_owned();
        let st = core.ui_state(false, false);
        let effects = core.dispatch(
            Event::DropResolved(ResolvedDrop {
                entries: vec![ResolvedEntry::PasteText("hello".into())],
                errors: vec!["Could not read file: permission denied".into()],
                from_paste: true,
                board: Some(board),
                ..Default::default()
            }),
            &st,
        );
        assert!(
            effects.iter().any(|e| matches!(e, Effect::Error(m) if m == "Could not read file: permission denied")),
            "{effects:?}",
        );
        assert!(!core.board().unwrap().items().is_empty(), "the text still lands");
    }

    #[test]
    fn a_board_import_reports_the_file_that_failed_beside_it() {
        let (mut core, _, _) = setup();
        library::create(&mut core, "Import", "");
        let board = core.board_id().unwrap().to_owned();
        let st = core.ui_state(false, false);
        let too_big = "This file is too large to import (max 1024 MB).";
        let effects = core.dispatch(
            Event::DropResolved(ResolvedDrop {
                entries: vec![ResolvedEntry::Board(DropFile { name: "board.pur".into(), bytes: vec![1, 2, 3] })],
                errors: vec![too_big.into()],
                board: Some(board),
                ..Default::default()
            }),
            &st,
        );
        assert!(
            effects.iter().any(|e| matches!(e, Effect::Error(m) if m == too_big)),
            "a board import must not swallow the batch's errors: {effects:?}",
        );
    }

    #[test]
    fn a_prepared_drop_for_another_board_is_discarded() {
        let (mut core, _, _) = setup();
        let st = core.ui_state(false, false);
        // No board open yet: a late result for a board the user already left must not create one.
        let effects = core.dispatch(
            Event::DropResolved(ResolvedDrop { board: Some("left-behind".into()), ..Default::default() }),
            &st,
        );
        assert!(effects.is_empty());
        assert!(core.board_id().is_none(), "a late drop must not open or create a board");
    }

    #[test]
    fn a_prepared_drop_lands_at_the_world_point_captured_at_input_time() {
        let (mut core, store, _) = setup();
        library::create(&mut core, "Prepared", "");
        let board = core.board_id().unwrap().to_owned();
        let bytes = tiny_png(8, 6, [9, 40, 200, 255]);
        let hash = blake3::hash(&bytes).to_hex().to_string();
        store.files.borrow_mut().insert(library::blob_path(Some(&board), &hash).unwrap(), bytes.clone());
        core.prime_media(crate::library::PrimedMedia {
            hash: hash.clone(), mime: "image/png".into(), width: 8., height: 6., size: bytes.len() as u64, dhash: None,
        });
        // The user pans and a second positioned paste moves `paste_at` while the worker runs.
        core.camera.x = 5_000.;
        core.camera.zoom = 0.25;
        core.paste_at = Some([-9_000., -9_000.]);
        let st = core.ui_state(false, false);
        let effects = core.dispatch(
            Event::DropResolved(ResolvedDrop {
                entries: vec![ResolvedEntry::MediaPrimed { name: "a.png".into(), hash }],
                at: Some([0., 0.]),
                target: Some([100., 200.]),
                board: Some(board),
                ..Default::default()
            }),
            &st,
        );
        assert!(!effects.iter().any(|e| matches!(e, Effect::Error(_))), "{effects:?}");
        let item = core.board().unwrap().items()[0].clone();
        assert!((item.x + item.width / 2. - 100.).abs() < 1e-6, "{item:?}");
        assert!((item.y + item.height / 2. - 200.).abs() < 1e-6, "{item:?}");
    }

    /// A right-lit gradient, so its dHash is defined (flat colour images have none) and survives
    /// being re-encoded at another size.
    fn gradient_png(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbaImage::from_fn(w, h, |x, _| {
            image::Rgba([(x * 255 / w.max(1)) as u8, 40, 90, 255])
        });
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    #[test]
    fn a_prepared_drop_primes_the_duplicate_check_with_its_dhash() {
        let (mut core, store, _) = setup();
        library::create(&mut core, "Prepared", "");
        let board = core.board_id().unwrap().to_owned();
        let original = gradient_png(64, 48);
        let first = library::store_blob(&mut core, "a.png", &original).unwrap();
        let id = core.board.as_mut().unwrap().new_id();
        let mut node = library::item(&id, Kind::Image, 0., 0.);
        node.width = first.width;
        node.height = first.height;
        node.asset = Some(first.id.clone());
        core.board.as_mut().unwrap().commit(Command::Put { items: vec![node] }).unwrap();
        let dhash = crate::dedup::dhash_from_bytes(&original).unwrap();
        store.files.borrow_mut().insert(library::blob_path(Some(&board), &first.id).unwrap(), original.clone());

        // A re-encoded, resized copy has different bytes and the same perceptual hash.
        let copy = gradient_png(32, 24);
        let hash = blake3::hash(&copy).to_hex().to_string();
        store.files.borrow_mut().insert(library::blob_path(Some(&board), &hash).unwrap(), copy.clone());
        core.prime_media(crate::library::PrimedMedia {
            hash: hash.clone(), mime: "image/png".into(), width: 32., height: 24., size: copy.len() as u64, dhash: Some(dhash),
        });
        let st = core.ui_state(false, false);
        let effects = core.dispatch(
            Event::DropResolved(ResolvedDrop {
                entries: vec![ResolvedEntry::MediaPrimed { name: "copy.png".into(), hash: hash.clone() }],
                target: Some([0., 0.]),
                board: Some(board),
                ..Default::default()
            }),
            &st,
        );
        assert!(!effects.iter().any(|e| matches!(e, Effect::Error(_))), "{effects:?}");
        assert!(effects.contains(&Effect::View), "a near-duplicate must warn: {effects:?}");
        assert_eq!(
            core.library.assets.get(&hash).and_then(|a| a.dhash),
            Some(dhash),
            "the stored asset keeps the perceptual hash the worker primed",
        );
    }

    #[test]
    fn a_resolved_text_paste_keeps_the_positioned_point_captured_at_input() {
        let (mut core, _, _) = setup();
        library::create(&mut core, "Paste", "");
        let board = core.board_id().unwrap().to_owned();
        core.dispatch(Event::Viewport([0., 0., 1000., 800.]), &Default::default());
        core.paste_at = Some([300., 500.]);
        // The shell captures the positioned-paste point when the paste is submitted.
        let target = core.drop_target(None, true);
        assert_eq!(target, [300., 500.]);
        // A pan while the worker runs must not move the text.
        core.camera.x = 4_000.;
        core.camera.zoom = 0.5;
        let st = core.ui_state(false, false);
        let effects = core.dispatch(
            Event::DropResolved(ResolvedDrop {
                entries: vec![ResolvedEntry::PasteText("hello".into())],
                target: Some(target),
                from_paste: true,
                board: Some(board),
                ..Default::default()
            }),
            &st,
        );
        assert!(!effects.iter().any(|e| matches!(e, Effect::Error(_))), "{effects:?}");
        let item = core.board().unwrap().items()[0].clone();
        assert!(((item.x + item.width / 2.) - 300.).abs() < 1e-6, "{item:?}");
        assert!(((item.y + item.height / 2.) - 500.).abs() < 1e-6, "{item:?}");
    }

    #[test]
    fn a_view_only_or_closed_board_never_accepts_a_drop() {
        let (mut core, store, _) = setup();
        assert!(!accepts_drop(&core), "home has no board to write to");
        library::create(&mut core, "Editable", "");
        assert!(accepts_drop(&core));
        core.library.locked_by = Some("peer".into());
        assert!(!accepts_drop(&core), "a view-only board is refused before any blob is stored");

        // The core rechecks on arrival too, so a drop that slips through writes nothing.
        let st = core.ui_state(false, false);
        let effects = core.dispatch(
            Event::Drop(DropPayload {
                items: vec![DropItem {
                    local_files: vec![DropFile { name: "a.png".into(), bytes: tiny_png(4, 3, [1, 2, 3, 255]) }],
                    ..Default::default()
                }],
                ..Default::default()
            }),
            &st,
        );
        assert!(effects.iter().any(|e| matches!(e, Effect::Error(_))), "{effects:?}");
        assert!(
            !store.files.borrow().keys().any(|name| name.contains("/blobs/")),
            "a view-only board must not receive blob files",
        );

        core.library.locked_by = None;
        assert!(accepts_drop(&core));
    }

    fn tiny_gif() -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(4, 3, image::Rgba([255, 0, 0, 255]));
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Gif).unwrap();
        out.into_inner()
    }

    fn tiny_tiff() -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(6, 5, image::Rgba([0, 255, 0, 255]));
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Tiff).unwrap();
        out.into_inner()
    }

    #[test]
    fn media_drop_lands_at_its_own_pixel_size_on_screen() {
        fn drop_sizes(zoom: f64, viewport: [f64; 4], files: &[(u32, u32)]) -> Vec<(f64, f64)> {
            let (mut core, _, _) = setup();
            library::create(&mut core, "Sizing", "");
            core.dispatch(Event::Viewport(viewport), &Default::default());
            core.camera.zoom = zoom;
            core.dispatch(
                Event::Drop(DropPayload {
                    items: files
                        .iter()
                        .map(|(w, h)| DropItem {
                            local_files: vec![DropFile {
                                name: format!("{w}x{h}.png"),
                                bytes: tiny_png(*w, *h, [10, 20, 30, 255]),
                            }],
                            ..Default::default()
                        })
                        .collect(),
                    at: Some([viewport[2] / 2., viewport[3] / 2.]),
                    ..Default::default()
                }),
                &Default::default(),
            );
            let mut sizes: Vec<(f64, f64)> = core
                .selection()
                .iter()
                .filter_map(|id| core.board().unwrap().get(id))
                .map(|n| (n.width, n.height))
                .collect();
            sizes.sort_by(|a, b| a.0.total_cmp(&b.0));
            sizes
        }

        // A 200×150 picture lands at its own 200 px on screen at every zoom.
        for (zoom, expected_w) in [(0.05, 4000.0), (0.5, 400.0), (1.0, 200.0), (4.0, 50.0)] {
            let sizes = drop_sizes(zoom, [0., 0., 1200., 800.], &[(200, 150)]);
            assert_eq!(sizes.len(), 1, "zoom {zoom}");
            assert!((sizes[0].0 - expected_w).abs() < 1e-6, "zoom {zoom}: {:?}", sizes[0]);
            assert!((sizes[0].1 - expected_w * 0.75).abs() < 1e-6, "zoom {zoom}: {:?}", sizes[0]);
        }

        // Too big for the view: it shrinks to 90% of the view (400×300 -> 360×270 on screen).
        let sizes = drop_sizes(1.0, [0., 0., 400., 300.], &[(800, 600)]);
        assert!((sizes[0].0 - 360.0).abs() < 1e-6, "{sizes:?}");
        assert!((sizes[0].1 - 270.0).abs() < 1e-6, "{sizes:?}");
        let sizes = drop_sizes(0.5, [0., 0., 400., 300.], &[(800, 600)]);
        assert!((sizes[0].0 - 720.0).abs() < 1e-6, "{sizes:?}");

        // A batch takes one factor from its largest item, so 100×50 and 400×200 stay 1:4.
        for (zoom, largest_w) in [(0.05, 8000.0), (0.5, 800.0), (1.0, 400.0), (4.0, 100.0)] {
            let sizes = drop_sizes(zoom, [0., 0., 1200., 800.], &[(100, 50), (400, 200)]);
            assert_eq!(sizes.len(), 2, "zoom {zoom}");
            assert!((sizes[0].0 - largest_w / 4.0).abs() < 1e-6, "zoom {zoom}: {sizes:?}");
            assert!((sizes[1].0 - largest_w).abs() < 1e-6, "zoom {zoom}: {sizes:?}");
            assert!((sizes[0].1 - largest_w / 8.0).abs() < 1e-6, "zoom {zoom}: {sizes:?}");
            assert!((sizes[1].1 - largest_w / 2.0).abs() < 1e-6, "zoom {zoom}: {sizes:?}");
        }
    }

    #[test]
    fn a_local_file_beats_the_small_preview_image_next_to_it() {
        let (mut core, _, _) = setup();
        library::create(&mut core, "Screenshot", "");
        core.dispatch(Event::Viewport([0., 0., 3000., 2000.]), &Default::default());
        core.dispatch(
            Event::Drop(DropPayload {
                items: vec![DropItem {
                    local_files: vec![DropFile { name: "Screenshot.png".into(), bytes: tiny_png(2000, 1200, [1, 2, 3, 255]) }],
                    images: vec![RawImage { uti: "public.tiff".into(), bytes: tiny_png(200, 120, [9, 9, 9, 255]) }],
                    ..Default::default()
                }],
                at: Some([1500., 1000.]),
                ..Default::default()
            }),
            &Default::default(),
        );
        let placed = core.board().unwrap().get(&core.selection()[0]).unwrap();
        assert_eq!((placed.width, placed.height), (2000.0, 1200.0), "the full screenshot, not its preview");
    }

    #[test]
    fn a_linked_preview_image_is_fetched_before_its_page() {
        let (mut core, _, _) = setup();
        library::create(&mut core, "Preview", "");
        const PAGE: &str = "https://www.magnific.com/free-photo/parrot_123.htm";
        const FULL: &str = "https://img.magnific.com/free-photo/parrot_123.jpg?w=2000";
        let fx = core.dispatch(
            Event::Drop(DropPayload {
                items: vec![DropItem {
                    urls: vec![PAGE.into()],
                    html: vec![format!(r#"<a href="{PAGE}"><img src="{FULL}" alt="parrot"></a>"#)],
                    ..Default::default()
                }],
                at: Some([100., 100.]),
                ..Default::default()
            }),
            &Default::default(),
        );
        let first = fx.iter().find_map(|e| match e { Effect::Fetch { url, .. } => Some(url.clone()), _ => None });
        assert_eq!(first.as_deref(), Some(FULL), "{fx:?}");
    }

    #[test]
    fn chrome_google_results_drop_prefers_the_imgres_image_then_og_then_thumbnail() {
        const THUMB: &str = "https://encrypted-tbn0.gstatic.com/images?q=tbn:ANd9GcThumb";
        const FULL: &str = "https://cdn.example.com/photos/cat-full.jpg?w=1600";
        const PAGE: &str = "https://example.com/cats/fluffy";
        // Recorded Chrome drag from a google.com/search "All" tab image card: gstatic thumbnail in
        // public.url plus the result anchor (imgurl / imgrefurl) and its thumbnail <img>.
        const HTML: &str = r#"<a href="https://www.google.com/imgres?imgurl=https%3A%2F%2Fcdn.example.com%2Fphotos%2Fcat-full.jpg%3Fw%3D1600&amp;imgrefurl=https%3A%2F%2Fexample.com%2Fcats%2Ffluffy&amp;tbnid=abc"><img src="https://encrypted-tbn0.gstatic.com/images?q=tbn:ANd9GcThumb" width="275" height="183" alt="Fluffy cat"></a>"#;
        fn google_payload() -> DropPayload {
            DropPayload {
                items: vec![DropItem {
                    // macOS Chrome also puts the grid thumbnail pixels on the pasteboard.
                    images: vec![RawImage { uti: "public.png".into(), bytes: tiny_png(275, 183, [4, 5, 6, 255]) }],
                    urls: vec![THUMB.into()],
                    html: vec![HTML.into()],
                    ..Default::default()
                }],
                at: Some([500., 400.]),
                ..Default::default()
            }
        }
        fn fetch_purpose(effects: &[Effect], url: &str) -> Option<String> {
            effects.iter().find_map(|effect| match effect {
                Effect::Fetch { url: fetched, purpose } if fetched == url => Some(purpose.clone()),
                _ => None,
            })
        }

        let resolved = resolve_payload(&google_payload());
        assert_eq!(resolved.entries.len(), 1);
        let ResolvedEntry::Fetch { url, hint_kind, fallbacks, local_fallback } = &resolved.entries[0] else {
            panic!("expected a fetch, got {:?}", resolved.entries);
        };
        assert_eq!(url, FULL, "the imgres image is preferred over the gstatic thumbnail");
        assert_eq!(*hint_kind, Kind::Image);
        assert_eq!(fallbacks, &vec![PAGE.to_owned(), THUMB.to_owned()]);
        assert!(local_fallback.is_some(), "the raw thumbnail stays as the last resort");

        let (mut core, _, _) = setup();
        library::create(&mut core, "Google drop", "");
        core.dispatch(Event::Viewport([0., 0., 1000., 800.]), &Default::default());
        let fx = core.dispatch(Event::Drop(google_payload()), &Default::default());
        let p_full = fetch_purpose(&fx, FULL).expect("full image is fetched first");
        assert!(fetch_purpose(&fx, THUMB).is_none(), "gstatic thumbnail is not the primary: {fx:?}");

        let retry = core.dispatch(
            Event::FileFailed {
                purpose: p_full,
                message: media::download_error(FULL, Some("HTTP 403")),
            },
            &Default::default(),
        );
        let p_page = fetch_purpose(&retry, PAGE).expect("source page is fetched for og:image");
        let og_html = br#"<!doctype html><html><head><meta property="og:image" content="https://cdn.example.com/photos/cat-og.jpg"></head></html>"#;
        let og_fx = core.dispatch(
            Event::File { purpose: p_page, name: "fluffy".into(), bytes: og_html.to_vec() },
            &Default::default(),
        );
        let p_og = fetch_purpose(&og_fx, "https://cdn.example.com/photos/cat-og.jpg")
            .expect("og:image is used when the anchor page has one");
        let landed = core.dispatch(
            Event::File { purpose: p_og, name: "cat-og.jpg".into(), bytes: tiny_png(1600, 1200, [9, 8, 7, 255]) },
            &Default::default(),
        );
        assert!(landed.iter().any(|e| matches!(e, Effect::Items { changed, .. } if changed.len() == 1)));
        let placed = core.board().unwrap().get(&core.selection()[0]).unwrap();
        assert_eq!((placed.width, placed.height), (900.0, 675.0), "a full image bigger than the view fits 90% of it");

        // Page without og:image: the grid thumbnail is kept, scaled up on screen.
        let (mut core, _, _) = setup();
        library::create(&mut core, "Google drop", "");
        core.dispatch(Event::Viewport([0., 0., 1000., 800.]), &Default::default());
        core.camera.zoom = 1.0;
        let fx = core.dispatch(Event::Drop(google_payload()), &Default::default());
        let p_full = fetch_purpose(&fx, FULL).expect("full image is fetched first");
        let retry = core.dispatch(
            Event::FileFailed {
                purpose: p_full,
                message: media::download_error(FULL, Some("HTTP 403")),
            },
            &Default::default(),
        );
        let p_page = fetch_purpose(&retry, PAGE).expect("source page is tried for og:image");
        let page_fx = core.dispatch(
            Event::File {
                purpose: p_page,
                name: "fluffy".into(),
                bytes: b"<!doctype html><html><body>No preview</body></html>".to_vec(),
            },
            &Default::default(),
        );
        let p_thumb = fetch_purpose(&page_fx, THUMB).expect("thumbnail is the last fallback");
        let thumb_fx = core.dispatch(
            Event::File { purpose: p_thumb, name: "thumb.png".into(), bytes: tiny_png(160, 120, [1, 2, 3, 255]) },
            &Default::default(),
        );
        assert!(thumb_fx.iter().any(|e| matches!(e, Effect::Items { changed, .. } if changed.len() == 1)));
        let placed = core.board().unwrap().get(&core.selection()[0]).unwrap();
        assert_eq!((placed.width, placed.height), (160.0, 120.0), "a thumbnail is not upscaled past its own pixels");
    }

    #[test]
    fn google_drop_falls_back_to_the_raw_thumbnail_when_every_url_fails() {
        const THUMB: &str = "https://encrypted-tbn0.gstatic.com/images?q=tbn:ANd9GcThumb";
        const FULL: &str = "https://cdn.example.com/photos/cat-full.jpg?w=1600";
        const PAGE: &str = "https://example.com/cats/fluffy";
        const HTML: &str = r#"<a href="https://www.google.com/imgres?imgurl=https%3A%2F%2Fcdn.example.com%2Fphotos%2Fcat-full.jpg%3Fw%3D1600&amp;imgrefurl=https%3A%2F%2Fexample.com%2Fcats%2Ffluffy&amp;tbnid=abc"><img src="https://encrypted-tbn0.gstatic.com/images?q=tbn:ANd9GcThumb"></a>"#;
        fn fetch_purpose(effects: &[Effect], url: &str) -> Option<String> {
            effects.iter().find_map(|effect| match effect {
                Effect::Fetch { url: fetched, purpose } if fetched == url => Some(purpose.clone()),
                _ => None,
            })
        }

        let (mut core, _, _) = setup();
        library::create(&mut core, "Google drop", "");
        core.dispatch(Event::Viewport([0., 0., 1000., 800.]), &Default::default());
        let fx = core.dispatch(
            Event::Drop(DropPayload {
                items: vec![DropItem {
                    images: vec![RawImage { uti: "public.png".into(), bytes: tiny_png(275, 183, [4, 5, 6, 255]) }],
                    urls: vec![THUMB.into()],
                    html: vec![HTML.into()],
                    ..Default::default()
                }],
                at: Some([500., 400.]),
                ..Default::default()
            }),
            &Default::default(),
        );
        let mut purpose = fetch_purpose(&fx, FULL).expect("full image first");
        for expected in [PAGE, THUMB] {
            let failed = core.dispatch(
                Event::FileFailed { purpose, message: media::download_error(expected, Some("HTTP 403")) },
                &Default::default(),
            );
            purpose = fetch_purpose(&failed, expected).expect("next candidate is tried");
        }
        let landed = core.dispatch(
            Event::FileFailed { purpose, message: media::download_error(THUMB, Some("HTTP 403")) },
            &Default::default(),
        );
        assert!(
            landed.iter().any(|e| matches!(e, Effect::Items { changed, .. } if changed.len() == 1)),
            "raw pasteboard thumbnail is placed after every URL fails: {landed:?}"
        );
        let placed = core.board().unwrap().get(&core.selection()[0]).unwrap();
        assert_eq!((placed.width, placed.height), (275.0, 183.0), "native size at zoom 1");
        assert!(landed.iter().all(|e| !matches!(e, Effect::Error(_))), "{landed:?}");
    }

    #[test]
    fn picked_media_scales_with_the_camera() {
        let (mut core, _, _) = setup();
        library::create(&mut core, "Picker", "");
        core.dispatch(Event::Viewport([0., 0., 1200., 800.]), &Default::default());
        core.camera.zoom = 0.5;
        let fx = core.dispatch(
            Event::File { purpose: "add-media".into(), name: "pick.png".into(), bytes: tiny_png(200, 150, [7, 8, 9, 255]) },
            &Default::default(),
        );
        assert!(fx.iter().any(|e| matches!(e, Effect::Items { changed, .. } if changed.len() == 1)), "{fx:?}");
        let placed = core.board().unwrap().get(&core.selection()[0]).unwrap();
        assert_eq!((placed.width, placed.height), (400.0, 300.0), "its own 200 px on screen at zoom 0.5");
    }

    #[test]
    fn fetched_media_batch_keeps_one_scale_as_images_arrive() {
        let (mut core, _, _) = setup();
        library::create(&mut core, "Fetched batch", "");
        core.dispatch(Event::Viewport([0., 0., 1200., 800.]), &Default::default());
        core.camera.zoom = 0.05;
        let fx = core.dispatch(
            Event::Drop(DropPayload {
                items: vec![
                    DropItem { urls: vec!["https://cdn.example.com/a.png".into()], ..Default::default() },
                    DropItem { urls: vec!["https://cdn.example.com/b.png".into()], ..Default::default() },
                ],
                at: Some([600., 400.]),
                ..Default::default()
            }),
            &Default::default(),
        );
        let purpose = |url: &str| {
            fx.iter().find_map(|effect| match effect {
                Effect::Fetch { url: fetched, purpose } if fetched == url => Some(purpose.clone()),
                _ => None,
            }).unwrap_or_else(|| panic!("fetch for {url}: {fx:?}"))
        };
        let p_a = purpose("https://cdn.example.com/a.png");
        let p_b = purpose("https://cdn.example.com/b.png");
        core.dispatch(
            Event::File { purpose: p_a, name: "a.png".into(), bytes: tiny_png(100, 50, [1, 2, 3, 255]) },
            &Default::default(),
        );
        core.dispatch(
            Event::File { purpose: p_b, name: "b.png".into(), bytes: tiny_png(400, 200, [4, 5, 6, 255]) },
            &Default::default(),
        );
        let mut sizes: Vec<(f64, f64)> = core
            .selection()
            .iter()
            .filter_map(|id| core.board().unwrap().get(id))
            .map(|n| (n.width, n.height))
            .collect();
        sizes.sort_by(|a, b| a.0.total_cmp(&b.0));
        assert_eq!(sizes.len(), 2);
        assert!((sizes[0].0 - 2000.0).abs() < 1e-6, "small item rescaled to the common factor: {sizes:?}");
        assert!((sizes[1].0 - 8000.0).abs() < 1e-6, "largest item sets the common factor: {sizes:?}");
        assert!((sizes[0].1 - 1000.0).abs() < 1e-6, "{sizes:?}");
        assert!((sizes[1].1 - 4000.0).abs() < 1e-6, "{sizes:?}");
    }

    #[test]
    fn representation_priority_and_no_duplicates() {
        let png = tiny_png(12, 10, [10, 20, 30, 255]);
        let gif = tiny_gif();
        let tiff = tiny_tiff();

        // 1. File promise beats raw image, local file, URL, and HTML — only 1 item produced.
        let payload = DropPayload {
            items: vec![DropItem {
                promised_files: vec![DropFile { name: "anim.gif".into(), bytes: gif.clone() }],
                images: vec![
                    RawImage { uti: "public.tiff".into(), bytes: tiff.clone() },
                    RawImage { uti: "public.png".into(), bytes: png.clone() },
                ],
                local_files: vec![DropFile { name: "local.png".into(), bytes: png.clone() }],
                urls: vec!["https://example.com/photo.png".into()],
                html: vec![r#"<img src="https://example.com/photo.png">"#.into()],
                text: Some("https://example.com/photo.png".into()),
            }],
            ..Default::default()
        };
        let resolved = resolve_payload(&payload);
        assert_eq!(resolved.entries.len(), 1);
        assert!(matches!(&resolved.entries[0], ResolvedEntry::Media { file: f, .. } if f.name == "anim.gif"));

        // 2. Raw image beats local file, URL, and HTML; GIF beats PNG beats TIFF without duplicates.
        let payload = DropPayload {
            items: vec![DropItem {
                images: vec![
                    RawImage { uti: "public.tiff".into(), bytes: tiff.clone() },
                    RawImage { uti: "public.png".into(), bytes: png.clone() },
                    RawImage { uti: "com.compuserve.gif".into(), bytes: gif.clone() },
                ],
                urls: vec!["https://example.com/photo.png".into()],
                html: vec![r#"<img src="https://example.com/photo.png">"#.into()],
                ..Default::default()
            }],
            ..Default::default()
        };
        let resolved = resolve_payload(&payload);
        assert_eq!(resolved.entries.len(), 1);
        assert!(matches!(&resolved.entries[0], ResolvedEntry::Media { file: f, .. } if f.name == "image.gif"));

        // 3. A page link around an <img>: the picture (largest srcset entry) first, the page after.
        let payload = DropPayload {
            items: vec![DropItem {
                urls: vec!["https://example.com/article".into()],
                html: vec![r#"<a href="https://example.com/article"><img src="https://cdn.example.com/s.jpg" srcset="https://cdn.example.com/s.jpg 400w, https://cdn.example.com/big.jpg 1600w"></a>"#.into()],
                ..Default::default()
            }],
            ..Default::default()
        };
        let resolved = resolve_payload(&payload);
        assert_eq!(resolved.entries.len(), 1);
        assert_eq!(
            resolved.entries[0],
            ResolvedEntry::Fetch {
                url: "https://cdn.example.com/big.jpg".into(),
                hint_kind: Kind::Image,
                fallbacks: vec!["https://example.com/article".into()],
                local_fallback: None,
            }
        );

        // 4. HTML fallback when no file/image/URL is present.
        let payload = DropPayload {
            items: vec![DropItem {
                html: vec![r#"<img src="https://cdn.example.com/a.jpg" srcset="https://cdn.example.com/a.jpg 1x, https://cdn.example.com/a@2x.jpg 2x">"#.into()],
                ..Default::default()
            }],
            ..Default::default()
        };
        let resolved = resolve_payload(&payload);
        assert_eq!(
            resolved.entries,
            vec![ResolvedEntry::Fetch {
                url: "https://cdn.example.com/a@2x.jpg".into(),
                hint_kind: Kind::Image,
                fallbacks: vec![],
                local_fallback: None,
            }]
        );
    }

    #[test]
    fn html_srcset_picks_largest_and_handles_commas_entities_and_data_uri() {
        // Cloudinary-style URLs containing commas + width descriptors.
        let html = r#"<img src="https://res.cloudinary.com/demo/w_400,f_auto/cat.jpg" srcset="https://res.cloudinary.com/demo/w_400,f_auto/cat.jpg 400w, https://res.cloudinary.com/demo/w_2000,q_auto,f_auto/cat.jpg 2000w, https://res.cloudinary.com/demo/w_800,f_auto/cat.jpg 800w">"#;
        assert_eq!(
            extract_html_media(html, None),
            vec![HtmlMedia::Url("https://res.cloudinary.com/demo/w_2000,q_auto,f_auto/cat.jpg".into())]
        );

        // HTML entities in signed query string + protocol-relative URL.
        let html = r#"<img src="//pbs.twimg.com/media/ABC?format=jpg&amp;name=large">"#;
        assert_eq!(
            extract_html_media(html, None),
            vec![HtmlMedia::Url("https://pbs.twimg.com/media/ABC?format=jpg&name=large".into())]
        );

        // <picture> collapses <source> + <img> into a single largest candidate.
        let html = r#"<picture><source srcset="https://cdn.site.com/pic-1600.webp 1600w, https://cdn.site.com/pic-800.webp 800w"><img src="https://cdn.site.com/pic-400.jpg"></picture>"#;
        assert_eq!(
            extract_html_media(html, None),
            vec![HtmlMedia::Url("https://cdn.site.com/pic-1600.webp".into())]
        );

        // <base href> resolves relative image paths when no separate page URL is provided (e.g. Windows CF_HTML SourceURL).
        let html = r#"<base href="https://art.example.com/gallery/index.html"><img src="/media/hero.png" srcset="small.jpg 400w, /media/large.jpg 1600w">"#;
        assert_eq!(
            extract_html_media(html, None),
            vec![HtmlMedia::Url("https://art.example.com/media/large.jpg".into())]
        );

        // Inline data:image/png;base64,... URI decodes directly to bytes.
        let png = tiny_png(4, 4, [1, 2, 3, 255]);
        let encoded = base64::engine::general_purpose::STANDARD.encode(&png);
        let html = format!(r#"<img src="data:image/png;base64,{encoded}">"#);
        let media = extract_html_media(&html, None);
        assert_eq!(media.len(), 1);
        assert!(matches!(&media[0], HtmlMedia::Data(f) if f.bytes == png));
    }

    #[test]
    fn url_classification_covers_media_embeds_and_invalid() {
        assert_eq!(
            classify_url("https://youtu.be/abcdefghijk?si=xyz"),
            UrlKind::Embed("https://www.youtube-nocookie.com/embed/abcdefghijk".into())
        );
        assert_eq!(
            classify_url("https://m.youtube.com/watch?v=abcdefghijk"),
            UrlKind::Embed("https://www.youtube-nocookie.com/embed/abcdefghijk".into())
        );
        assert_eq!(
            classify_url("https://vimeo.com/948271630/ghost-ship"),
            UrlKind::Embed("https://player.vimeo.com/video/948271630".into())
        );
        assert_eq!(
            classify_url("https://cdn.example.com/loop.gif?v=1"),
            UrlKind::DirectMedia { url: "https://cdn.example.com/loop.gif?v=1".into(), hint_kind: Kind::Gif }
        );
        assert_eq!(
            classify_url("https://cdn.example.com/clip.mp4"),
            UrlKind::DirectMedia { url: "https://cdn.example.com/clip.mp4".into(), hint_kind: Kind::Video }
        );
        assert_eq!(
            classify_url("https://images.unsplash.com/photo-123?w=1600"),
            UrlKind::DirectMedia { url: "https://images.unsplash.com/photo-123?w=1600".into(), hint_kind: Kind::Image }
        );
        assert!(matches!(classify_url("javascript:alert(1)"), UrlKind::Invalid(_)));
        assert!(matches!(classify_url("https://user:pass@example.com/a.png"), UrlKind::Invalid(_)));
    }

    #[test]
    fn multi_drop_lands_as_tidy_group_at_drop_point_and_url_fallback_recovers() {
        let (mut core, _, _) = setup();
        library::create(&mut core, "Drop test", "");
        core.dispatch(Event::Viewport([0., 0., 1000., 800.]), &Default::default());

        // Drop 3 images at [700, 300] -> tidy non-overlapping group centered at [700, 300].
        let fx = core.dispatch(
            Event::Drop(DropPayload {
                items: vec![
                    DropItem {
                        promised_files: vec![DropFile { name: "a.png".into(), bytes: tiny_png(120, 80, [255, 0, 0, 255]) }],
                        ..Default::default()
                    },
                    DropItem {
                        promised_files: vec![DropFile { name: "b.gif".into(), bytes: tiny_gif() }],
                        ..Default::default()
                    },
                    DropItem {
                        promised_files: vec![DropFile { name: "c.png".into(), bytes: tiny_png(100, 90, [0, 0, 255, 255]) }],
                        ..Default::default()
                    },
                ],
                at: Some([700., 300.]),
                ..Default::default()
            }),
            &Default::default(),
        );
        assert!(!fx.iter().any(|e| matches!(e, Effect::Error(_))), "{fx:?}");
        let items = core.board().unwrap().items();
        assert_eq!(items.len(), 3);
        assert!(items.iter().any(|n| n.kind == Kind::Gif));
        for (i, a) in items.iter().enumerate() {
            for b in &items[i + 1..] {
                assert!(
                    a.x + a.width <= b.x || b.x + b.width <= a.x || a.y + a.height <= b.y || b.y + b.height <= a.y,
                    "dropped items overlapped: {a:?} vs {b:?}"
                );
            }
        }
        let min_x = items.iter().map(|n| n.x).fold(f64::INFINITY, f64::min);
        let max_x = items.iter().map(|n| n.x + n.width).fold(f64::NEG_INFINITY, f64::max);
        let min_y = items.iter().map(|n| n.y).fold(f64::INFINITY, f64::min);
        let max_y = items.iter().map(|n| n.y + n.height).fold(f64::NEG_INFINITY, f64::max);
        assert!(((min_x + max_x) / 2.0 - 700.0).abs() < 1.0);
        assert!(((min_y + max_y) / 2.0 - 300.0).abs() < 1.0);

        // Dragging a linked image where public.url is an HTML page fetches the <img src> first.
        let fx = core.dispatch(
            Event::Drop(DropPayload {
                items: vec![DropItem {
                    urls: vec!["https://example.com/post/42".into()],
                    html: vec![r#"<a href="https://example.com/post/42"><img src="https://cdn.example.com/hero.png"></a>"#.into()],
                    ..Default::default()
                }],
                at: Some([250., 220.]),
                ..Default::default()
            }),
            &Default::default(),
        );
        let first_purpose = fx.iter().find_map(|e| match e {
            Effect::Fetch { url, purpose } if url == "https://cdn.example.com/hero.png" => Some(purpose.clone()),
            _ => None,
        }).expect("the <img> is fetched first");
        assert_eq!(core.busy(), Some("Fetching media…"));
        let landed = core.dispatch(
            Event::File { purpose: first_purpose, name: "hero.png".into(), bytes: tiny_png(40, 20, [9, 9, 9, 255]) },
            &Default::default(),
        );
        assert!(landed.iter().any(|e| matches!(e, Effect::Items { changed, .. } if changed.len() == 1)));
        assert!(core.busy().is_none());
        let hero = core.board().unwrap().get(&core.selection()[0]).unwrap();
        assert!((hero.x + hero.width / 2.0 - 250.0).abs() < 1.0);
        assert!((hero.y + hero.height / 2.0 - 220.0).abs() < 1.0);

        // Two HTML <img> URLs dropped together pack tidily around the drop point as fetches complete.
        let fx = core.dispatch(
            Event::Drop(DropPayload {
                items: vec![DropItem {
                    html: vec![
                        r#"<img src="https://cdn.example.com/1.png"><img src="https://cdn.example.com/2.png">"#.into(),
                    ],
                    ..Default::default()
                }],
                at: Some([400., 500.]),
                ..Default::default()
            }),
            &Default::default(),
        );
        let purposes: Vec<String> = fx
            .iter()
            .filter_map(|e| match e {
                Effect::Fetch { purpose, .. } => Some(purpose.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(purposes.len(), 2);
        let _ = core.dispatch(
            Event::File { purpose: purposes[0].clone(), name: "1.png".into(), bytes: tiny_png(80, 60, [1, 2, 3, 255]) },
            &Default::default(),
        );
        let _ = core.dispatch(
            Event::File { purpose: purposes[1].clone(), name: "2.png".into(), bytes: tiny_png(80, 60, [4, 5, 6, 255]) },
            &Default::default(),
        );
        assert!(core.busy().is_none());
        let batch_items: Vec<_> = core
            .selection()
            .iter()
            .map(|id| core.board().unwrap().get(id).unwrap())
            .collect();
        assert_eq!(batch_items.len(), 2);
        let (a, b) = (batch_items[0], batch_items[1]);
        assert!(a.x + a.width <= b.x || b.x + b.width <= a.x || a.y + a.height <= b.y || b.y + b.height <= a.y);

        // Failed URL with no fallback clears busy and emits a clear error toast.
        let fx = core.dispatch(
            Event::Drop(DropPayload {
                items: vec![DropItem {
                    urls: vec!["https://private.example.com/secret.png".into()],
                    ..Default::default()
                }],
                at: Some([100., 100.]),
                ..Default::default()
            }),
            &Default::default(),
        );
        let fail_purpose = fx.iter().find_map(|e| match e {
            Effect::Fetch { purpose, .. } => Some(purpose.clone()),
            _ => None,
        }).unwrap();
        let err_fx = core.dispatch(
            Event::FileFailed {
                purpose: fail_purpose,
                message: "Could not download media: the site blocked access (403).".into(),
            },
            &Default::default(),
        );
        assert!(err_fx.iter().any(|e| matches!(e, Effect::Error(m) if m.contains("403"))));
        assert!(core.busy().is_none());
    }

    #[test]
    fn paste_uses_same_drop_path_for_web_image_url_and_text() {
        let (mut core, _, _) = setup();
        library::create(&mut core, "Paste test", "");
        core.dispatch(Event::Viewport([0., 0., 1000., 800.]), &Default::default());

        // Pasting a copied web image (PNG + HTML + plain text URL) imports the PNG once, no duplicate.
        let fx = core.dispatch(
            Event::Drop(DropPayload {
                items: vec![DropItem {
                    images: vec![RawImage { uti: "public.png".into(), bytes: tiny_png(30, 20, [1, 2, 3, 255]) }],
                    html: vec![r#"<img src="https://example.com/copied.png">"#.into()],
                    text: Some("https://example.com/copied.png".into()),
                    ..Default::default()
                }],
                from_paste: true,
                ..Default::default()
            }),
            &Default::default(),
        );
        assert!(fx.iter().any(|e| matches!(e, Effect::Items { changed, .. } if changed.len() == 1)));
        assert!(!fx.iter().any(|e| matches!(e, Effect::Fetch { .. })));

        // Pasting a YouTube link creates an Embed item immediately.
        let fx = core.dispatch(
            Event::Drop(DropPayload {
                items: vec![DropItem {
                    text: Some("https://youtu.be/abcdefghijk".into()),
                    ..Default::default()
                }],
                from_paste: true,
                ..Default::default()
            }),
            &Default::default(),
        );
        assert!(fx.iter().any(|e| matches!(e, Effect::Items { changed, .. } if changed.len() == 1)));
        let embed = core.board().unwrap().get(&core.selection()[0]).unwrap();
        assert_eq!(embed.kind, Kind::Embed);
        assert_eq!(embed.url.as_deref(), Some("https://www.youtube-nocookie.com/embed/abcdefghijk"));

        // Pasting an image URL triggers Effect::Fetch immediately.
        let fx = core.dispatch(
            Event::Drop(DropPayload {
                items: vec![DropItem {
                    text: Some("https://example.com/art.webp".into()),
                    ..Default::default()
                }],
                from_paste: true,
                ..Default::default()
            }),
            &Default::default(),
        );
        assert!(fx.iter().any(|e| matches!(e, Effect::Fetch { url, .. } if url == "https://example.com/art.webp")));

        // Pasting plain text (even with non-media HTML from a browser) creates a text item.
        let fx = core.dispatch(
            Event::Drop(DropPayload {
                items: vec![DropItem {
                    html: vec!["<span>Reference note</span>".into()],
                    text: Some("Reference note".into()),
                    ..Default::default()
                }],
                from_paste: true,
                ..Default::default()
            }),
            &Default::default(),
        );
        assert!(fx.iter().any(|e| matches!(e, Effect::Items { changed, .. } if changed.len() == 1)));
        let note = core.board().unwrap().get(&core.selection()[0]).unwrap();
        assert_eq!(note.text, "Reference note");
    }

    #[test]
    fn paste_prefers_the_miref_items_payload_over_the_rich_preview_png() {
        let (mut source, _, _) = setup();
        library::create(&mut source, "Source", "");
        let mut note = library::item("note", Kind::Note, 40., 40.);
        note.text = "Copied note".into();
        source.commit_board(Command::Put { items: vec![note] });
        source.selection = vec!["note".into()];
        let payload = crate::ops::copy(&mut source, false)
            .into_iter()
            .find_map(|e| match e {
                Effect::CopyRich { text, .. } => Some(text),
                _ => None,
            })
            .expect("rich clipboard payload");
        assert!(payload.starts_with("miref-items:v2:"));

        let (mut core, _, _) = setup();
        library::create(&mut core, "Target", "");
        core.dispatch(Event::Viewport([0., 0., 1000., 800.]), &Default::default());
        let before = core.board().unwrap().items().len();
        let fx = core.dispatch(
            Event::Drop(DropPayload {
                items: vec![DropItem {
                    images: vec![RawImage { uti: "public.png".into(), bytes: tiny_png(30, 20, [1, 2, 3, 255]) }],
                    text: Some(payload),
                    ..Default::default()
                }],
                from_paste: true,
                ..Default::default()
            }),
            &Default::default(),
        );
        assert!(!fx.iter().any(|e| matches!(e, Effect::Fetch { .. })), "{fx:?}");
        let items = core.board().unwrap().items();
        assert_eq!(items.len(), before + 1, "one pasted note, no clipboard image item");
        let pasted = core.board().unwrap().get(&core.selection()[0]).unwrap();
        assert_eq!(pasted.kind, Kind::Note);
        assert_eq!(pasted.text, "Copied note");
        assert!(items.iter().all(|n| n.kind != Kind::Image), "the preview PNG stays out of the board");
    }

    #[test]
    fn pinterest_artstation_google_images_and_og_image_fixtures() {
        let (mut core, _, _) = setup();
        library::create(&mut core, "Web drops", "");
        core.dispatch(Event::Viewport([0., 0., 1000., 800.]), &Default::default());

        // 1. Pinterest feed card drag: pin page in public.url + 236x/736x srcset in HTML -> prefers /originals/, fallback /736x/.
        let pin_payload = DropPayload {
            items: vec![DropItem {
                urls: vec!["https://www.pinterest.com/pin/1234567890/".into()],
                html: vec![r#"<a href="https://www.pinterest.com/pin/1234567890/"><img src="https://i.pinimg.com/236x/ab/cd/ef/a1b2c3.jpg" srcset="https://i.pinimg.com/236x/ab/cd/ef/a1b2c3.jpg 1x, https://i.pinimg.com/474x/ab/cd/ef/a1b2c3.jpg 2x, https://i.pinimg.com/736x/ab/cd/ef/a1b2c3.jpg 3x"></a>"#.into()],
                ..Default::default()
            }],
            ..Default::default()
        };
        let resolved = resolve_payload(&pin_payload);
        assert_eq!(
            resolved.entries,
            vec![ResolvedEntry::Fetch {
                url: "https://i.pinimg.com/originals/ab/cd/ef/a1b2c3.jpg".into(),
                hint_kind: Kind::Image,
                fallbacks: vec![
                    "https://i.pinimg.com/736x/ab/cd/ef/a1b2c3.jpg".into(),
                    "https://www.pinterest.com/pin/1234567890/".into(),
                ],
                local_fallback: None,
            }]
        );

        // Bare 236x Pinterest image URL upgrades to /originals/, falls back to /736x/ on 404.
        let fx = core.dispatch(
            Event::Drop(DropPayload {
                items: vec![DropItem {
                    urls: vec!["https://i.pinimg.com/236x/11/22/33/pin.jpg".into()],
                    ..Default::default()
                }],
                ..Default::default()
            }),
            &Default::default(),
        );
        let p_orig = fx.iter().find_map(|e| match e {
            Effect::Fetch { url, purpose } if url == "https://i.pinimg.com/originals/11/22/33/pin.jpg" => Some(purpose.clone()),
            _ => None,
        }).expect("expected /originals/ fetch");
        let retry = core.dispatch(
            Event::FileFailed {
                purpose: p_orig,
                message: media::download_error("https://i.pinimg.com/originals/11/22/33/pin.jpg", Some("HTTP 404")),
            },
            &Default::default(),
        );
        let p_736 = retry.iter().find_map(|e| match e {
            Effect::Fetch { url, purpose } if url == "https://i.pinimg.com/736x/11/22/33/pin.jpg" => Some(purpose.clone()),
            _ => None,
        }).expect("expected /736x/ fallback fetch");
        let landed = core.dispatch(
            Event::File { purpose: p_736, name: "pin.jpg".into(), bytes: tiny_png(20, 30, [10, 20, 30, 255]) },
            &Default::default(),
        );
        assert!(landed.iter().any(|e| matches!(e, Effect::Items { changed, .. } if changed.len() == 1)));

        // 2. ArtStation gallery drag with timestamped smaller_square -> tries /4k/ then /large/.
        let as_card = DropPayload {
            items: vec![DropItem {
                urls: vec!["https://www.artstation.com/artwork/o2z1Jk".into()],
                html: vec![r#"<a href="https://www.artstation.com/artwork/o2z1Jk"><img src="https://cdna.artstation.com/p/assets/images/images/050/123/456/20240501120000/smaller_square/ship.jpg?1714564800"></a>"#.into()],
                ..Default::default()
            }],
            ..Default::default()
        };
        let resolved = resolve_payload(&as_card);
        let ResolvedEntry::Fetch { url, fallbacks, .. } = &resolved.entries[0] else {
            panic!("expected Fetch");
        };
        assert_eq!(url, "https://cdna.artstation.com/p/assets/images/images/050/123/456/4k/ship.jpg?1714564800");
        assert_eq!(fallbacks[0], "https://cdna.artstation.com/p/assets/images/images/050/123/456/large/ship.jpg?1714564800");
        assert!(fallbacks.iter().any(|u| u == "https://www.artstation.com/artwork/o2z1Jk"));

        // Direct ArtStation /large/ image tries /4k/ first and falls back to /large/.
        let as_large = DropPayload {
            items: vec![DropItem {
                urls: vec!["https://cdna.artstation.com/p/assets/images/images/050/123/456/large/hero.jpg?1714564800".into()],
                ..Default::default()
            }],
            ..Default::default()
        };
        assert_eq!(
            resolve_payload(&as_large).entries,
            vec![ResolvedEntry::Fetch {
                url: "https://cdna.artstation.com/p/assets/images/images/050/123/456/4k/hero.jpg?1714564800".into(),
                hint_kind: Kind::Image,
                fallbacks: vec!["https://cdna.artstation.com/p/assets/images/images/050/123/456/large/hero.jpg?1714564800".into()],
                local_fallback: None,
            }]
        );

        // 3. Page-URL-only drop (ArtStation artwork page) extracts og:image, tries /4k/, falls back to /large/.
        let fx = core.dispatch(
            Event::Drop(DropPayload {
                items: vec![DropItem {
                    urls: vec!["https://www.artstation.com/artwork/o2z1Jk".into()],
                    ..Default::default()
                }],
                ..Default::default()
            }),
            &Default::default(),
        );
        let p_page = fx.iter().find_map(|e| match e {
            Effect::Fetch { url, purpose } if url == "https://www.artstation.com/artwork/o2z1Jk" => Some(purpose.clone()),
            _ => None,
        }).expect("expected artwork page fetch");
        let artwork_html = br#"<!doctype html><html><head>
            <meta property="og:title" content="Ghost Ship">
            <meta content="https://cdnb.artstation.com/p/assets/images/images/050/123/456/large/ship.jpg?1714564800" property="og:image">
        </head><body></body></html>"#;
        let og_fx = core.dispatch(
            Event::File { purpose: p_page, name: "o2z1Jk".into(), bytes: artwork_html.to_vec() },
            &Default::default(),
        );
        let p_4k = og_fx.iter().find_map(|e| match e {
            Effect::Fetch { url, purpose } if url == "https://cdnb.artstation.com/p/assets/images/images/050/123/456/4k/ship.jpg?1714564800" => Some(purpose.clone()),
            _ => None,
        }).expect("expected 4k upgrade from og:image");
        let fb_fx = core.dispatch(
            Event::FileFailed {
                purpose: p_4k,
                message: media::download_error("https://cdnb.artstation.com/p/assets/images/images/050/123/456/4k/ship.jpg?1714564800", Some("HTTP 404")),
            },
            &Default::default(),
        );
        let p_large = fb_fx.iter().find_map(|e| match e {
            Effect::Fetch { url, purpose } if url == "https://cdnb.artstation.com/p/assets/images/images/050/123/456/large/ship.jpg?1714564800" => Some(purpose.clone()),
            _ => None,
        }).expect("expected /large/ fallback");
        let landed = core.dispatch(
            Event::File { purpose: p_large, name: "ship.jpg".into(), bytes: tiny_png(64, 48, [99, 10, 10, 255]) },
            &Default::default(),
        );
        assert!(landed.iter().any(|e| matches!(e, Effect::Items { changed, .. } if changed.len() == 1)));

        // 4. Google Images result drag unwraps imgurl and keeps thumbnail as fallback (and HTML-only doesn't duplicate).
        let google_payload = DropPayload {
            items: vec![DropItem {
                urls: vec!["https://www.google.com/imgres?imgurl=https%3A%2F%2Fart.example.com%2Ffull%2Fpainting.png%3Fw%3D2400&imgrefurl=https%3A%2F%2Fart.example.com%2Fpost&tbnid=xyz".into()],
                html: vec![r#"<a href="https://www.google.com/imgres?imgurl=https%3A%2F%2Fart.example.com%2Ffull%2Fpainting.png%3Fw%3D2400&amp;imgrefurl=https%3A%2F%2Fart.example.com%2Fpost"><img src="https://encrypted-tbn0.gstatic.com/images?q=tbn:ANd9GcAbCd"></a>"#.into()],
                ..Default::default()
            }],
            ..Default::default()
        };
        let resolved = resolve_payload(&google_payload);
        assert_eq!(resolved.entries.len(), 1);
        assert!(matches!(
            &resolved.entries[0],
            ResolvedEntry::Fetch { url, .. } if url == "https://art.example.com/full/painting.png?w=2400"
        ));

        let google_html_only = DropPayload {
            items: vec![DropItem {
                html: vec![r#"<a href="https://www.google.com/imgres?imgurl=https%3A%2F%2Fi.pinimg.com%2F474x%2Faa%2Fbb%2Fcc%2Fref.jpg&amp;imgrefurl=https%3A%2F%2Fwww.pinterest.com%2Fpin%2F1%2F"><img src="data:image/jpeg;base64,/9j/4AAQ"></a>"#.into()],
                ..Default::default()
            }],
            ..Default::default()
        };
        let resolved = resolve_payload(&google_html_only);
        assert_eq!(
            resolved.entries,
            vec![ResolvedEntry::Fetch {
                url: "https://i.pinimg.com/originals/aa/bb/cc/ref.jpg".into(),
                hint_kind: Kind::Image,
                fallbacks: vec![
                    "https://i.pinimg.com/736x/aa/bb/cc/ref.jpg".into(),
                    "https://i.pinimg.com/474x/aa/bb/cc/ref.jpg".into(),
                ],
                local_fallback: None,
            }]
        );

        // 5. HTML page with no og:image fails with a clear host-scoped error instead of silently dropping.
        let fx = core.dispatch(
            Event::Drop(DropPayload {
                items: vec![DropItem {
                    urls: vec!["https://blocked.example.org/gallery/empty".into()],
                    ..Default::default()
                }],
                ..Default::default()
            }),
            &Default::default(),
        );
        let p_empty = fx.iter().find_map(|e| match e {
            Effect::Fetch { purpose, .. } => Some(purpose.clone()),
            _ => None,
        }).unwrap();
        let err_fx = core.dispatch(
            Event::File { purpose: p_empty, name: "empty".into(), bytes: b"<html><body>No image here</body></html>".to_vec() },
            &Default::default(),
        );
        assert!(err_fx.iter().any(|e| matches!(e, Effect::Error(m) if m.contains("Couldn't download the image from blocked.example.org"))), "{err_fx:?}");
        assert!(core.busy().is_none());

        // 6. og:image returning HTML stops after one hop (no infinite loop) and reports clear host error.
        let fx = core.dispatch(
            Event::Drop(DropPayload {
                items: vec![DropItem {
                    urls: vec!["https://loop.example.net/page".into()],
                    ..Default::default()
                }],
                ..Default::default()
            }),
            &Default::default(),
        );
        let p_loop = fx.iter().find_map(|e| match e { Effect::Fetch { purpose, .. } => Some(purpose.clone()), _ => None }).unwrap();
        let hop = core.dispatch(
            Event::File {
                purpose: p_loop,
                name: "page".into(),
                bytes: br#"<html><head><meta property="og:image" content="https://cdn.loop.example.net/not-an-image"></head></html>"#.to_vec(),
            },
            &Default::default(),
        );
        let p_hop = hop.iter().find_map(|e| match e {
            Effect::Fetch { url, purpose } if url == "https://cdn.loop.example.net/not-an-image" => Some(purpose.clone()),
            _ => None,
        }).expect("expected og:image hop");
        let done = core.dispatch(
            Event::File {
                purpose: p_hop,
                name: "not-an-image".into(),
                bytes: br#"<html><head><meta property="og:image" content="https://loop.example.net/page"></head></html>"#.to_vec(),
            },
            &Default::default(),
        );
        assert!(!done.iter().any(|e| matches!(e, Effect::Fetch { .. })));
        assert!(done.iter().any(|e| matches!(e, Effect::Error(m) if m.contains("Couldn't download the image from cdn.loop.example.net"))), "{done:?}");
    }
}
