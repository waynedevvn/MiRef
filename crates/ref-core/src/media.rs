//! Media playback state, URL fetching, replacement, source links, and sample board helpers.
use crate::i18n::{tr, trf};
use crate::{Core, Effect, camera, library, settings, sync};
use anyhow::{Result, ensure};
use ref_editor::{Command, Kind, Node};
use std::collections::BTreeMap;

/// File extensions offered when picking local media or replacing an existing media item.
pub const MEDIA_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "webp", "gif", "avif", "heic", "heif", "bmp", "tif", "tiff", "qoi", "svg", "ico",
    "mp4", "webm",
];

/// Playback rates cycled by the media player speed button.
pub const SPEEDS: [f64; 6] = [0.25, 0.5, 1.0, 1.5, 2.0, 4.0];

/// Per-item playback state for a GIF or video on the board.
#[derive(Clone, Debug, PartialEq)]
pub struct Playback {
    /// Whether playback is currently advancing.
    pub playing: bool,
    /// Current playback time in seconds (videos) or 0-based frame index (GIFs).
    pub time: f64,
    /// Total duration in seconds (videos) or total frame count (GIFs).
    pub duration: f64,
    /// Whether playback loops automatically at the end.
    pub looping: bool,
    /// Whether audio output is muted.
    pub muted: bool,
    /// Audio output volume in `0.0..=1.0`.
    pub volume: f64,
    /// Playback speed multiplier from `SPEEDS`.
    pub speed: f64,
    /// True while the mute comes from board autoplay rather than the user; opening the
    /// player for a video then turns audio on.
    pub auto_muted: bool,
}

impl Default for Playback {
    fn default() -> Self {
        Self {
            playing: false,
            time: 0.0,
            duration: 0.0,
            looping: true,
            muted: true,
            volume: 1.0,
            speed: 1.0,
            auto_muted: false,
        }
    }
}

impl Playback {
    /// Build the [`Effect::Media`] command without seeking (for play/pause/loop/mute/volume/speed).
    pub fn effect(&self, id: &str) -> Effect {
        self.effect_with_seek(id, None)
    }

    /// Build the [`Effect::Media`] command with an explicit seek target.
    pub fn seek_effect(&self, id: &str, target: f64) -> Effect {
        self.effect_with_seek(id, Some(target))
    }

    fn effect_with_seek(&self, id: &str, seek: Option<f64>) -> Effect {
        Effect::Media {
            id: id.into(),
            playing: self.playing,
            time: self.time,
            seek,
            looping: self.looping,
            muted: self.muted,
            volume: self.volume,
            speed: self.speed,
        }
    }
}

/// Desktop browser User-Agent sent by shell URL downloads so CDNs (Pinterest, ArtStation, etc.) do not block requests.
pub const BROWSER_USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36";

/// Accept header sent by shell URL downloads. Neutral on purpose: an image-first list makes CDNs
/// negotiate a re-encoded WebP/AVIF instead of the file the URL names.
pub const MEDIA_ACCEPT_HEADER: &str = "*/*";

/// Default size for a newly placed hosted video embed item.
pub const EMBED_WIDTH: f64 = 480.0;
/// Default height for a newly placed hosted video embed item.
pub const EMBED_HEIGHT: f64 = 270.0;

/// Largest share of the viewport (each side) a freshly placed drop may cover on screen.
pub const PLACE_SCREEN_SHARE: f64 = 0.9;

/// World scale for media placed by a drop, paste, picker or URL fetch.
///
/// Always 1: a picture lands at its raw size (one image pixel = one world unit) whatever the
/// zoom, like PureRef (owner 02/12: the zoom-dependent size was wrong). `sizes` is kept so callers
/// stay unchanged.
pub(crate) fn placement_scale(_core: &Core, _sizes: &[(f64, f64)]) -> f64 {
    1.0
}

/// World scale for a selection copied to another board at a different zoom.
///
/// Keeps the grabbed selection at its on-screen size: a selection whose world bounding box is
/// `sel_w × sel_h` fills `sel_w * source_zoom` screen pixels on the source, so the same pixel size
/// on the target is `sel_w * source_zoom / target_zoom` world units — capped to
/// [`PLACE_SCREEN_SHARE`] of the target viewport:
/// `s = min(source_zoom, 0.9 * vw / sel_w, 0.9 * vh / sel_h) / target_zoom`.
/// Only an invalid zoom falls back to `1.0`; a non-finite or non-positive selection or viewport
/// side just skips the viewport cap and keeps the plain zoom ratio, so a caller never divides by
/// zero and a caller with a degenerate selection still keeps its on-screen size.
pub fn transfer_scale(
    source_zoom: f64,
    selection: [f64; 2],
    viewport: [f64; 4],
    target_zoom: f64,
) -> f64 {
    let valid = |side: f64| side.is_finite() && side > 0.0;
    let [sel_w, sel_h] = selection;
    if !valid(source_zoom) || !valid(target_zoom) {
        return 1.0;
    }
    let mut on_screen = source_zoom;
    let [_, _, vw, vh] = viewport;
    if valid(sel_w) && valid(sel_h) && valid(vw) && valid(vh) {
        on_screen = on_screen
            .min(vw * PLACE_SCREEN_SHARE / sel_w)
            .min(vh * PLACE_SCREEN_SHARE / sel_h);
    }
    let scale = on_screen / target_zoom;
    if scale.is_finite() && scale > 0.0 { scale } else { 1.0 }
}

/// Native size of a placed media node: its asset's pixels when known, else its current box.
pub(crate) fn native_media_size(core: &Core, node: &Node) -> (f64, f64) {
    node.asset
        .as_ref()
        .and_then(|id| core.library.assets.get(id))
        .filter(|asset| asset.width > 0.0 && asset.height > 0.0)
        .map_or((node.width, node.height), |asset| (asset.width, asset.height))
}

/// Resize a media node around its centre with a placement scale.
pub(crate) fn scale_media_node(core: &Core, node: &mut Node, scale: f64) {
    if !matches!(node.kind, Kind::Image | Kind::Gif | Kind::Video) || node.asset.is_none() {
        return;
    }
    let (width, height) = native_media_size(core, node);
    let cx = node.x + node.width / 2.0;
    let cy = node.y + node.height / 2.0;
    node.width = width * scale;
    node.height = height * scale;
    node.x = cx - node.width / 2.0;
    node.y = cy - node.height / 2.0;
}

/// Exact world-space placement captured from a PureRef clipboard item, bypassing auto-scale and packing.
#[derive(Clone, Debug, PartialEq)]
pub struct ExactPlacement {
    /// Index of the item in the parsed PureRef scene.
    pub index: usize,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub rotation: f64,
    pub flip_x: bool,
    pub flip_y: bool,
    pub crop: Option<[f64; 4]>,
    /// Lasso outline normalized inside `crop` for a non-rectangular PureRef crop.
    pub crop_mask: Option<Vec<[f64; 2]>>,
    pub opacity: f64,
    pub z: f64,
    pub name: String,
    pub group: Option<String>,
    /// Axis-aligned bounding box in PureRef world space `[min_x, min_y, max_x, max_y]`, used to
    /// crop this item from the clipboard composite if its source URL fails to download.
    pub world_bounds: [f64; 4],
    /// Source pixel size PureRef recorded; a source of another size takes the fallback.
    pub expected: Option<(u32, u32)>,
    /// The PureRef transform is a plain scale/rotate/flip (no skew or projection), so the item's
    /// composite region can be cut back into its own image.
    pub exact: bool,
}

/// Active multi-item PureRef clipboard paste awaiting async URL fetches and fallback resolution.
#[derive(Clone, Debug)]
pub struct PureRefBatch {
    pub target: [f64; 2],
    /// World offset from PureRef scene coordinates to the board.
    pub offset: [f64; 2],
    pub scene_bounds: [f64; 4],
    /// World bounds of every copied item by scene index (overlap test for composite recovery).
    pub all_bounds: Vec<[f64; 4]>,
    pub composite: Option<crate::drop::DropFile>,
    pub placed_ids: Vec<String>,
    pub failed: Vec<ExactPlacement>,
    /// Image records the parser could not decode; counted in the summary toast.
    pub unrecoverable: usize,
    /// Composite regions with no decoded bounds (see `ClipboardScene::unknown_regions`); while any
    /// exist no failed item is recovered from a composite crop.
    pub unknown_regions: usize,
    /// Distinct `(source URL, recorded size)` pairs not yet requested, each with every item that
    /// shows it.
    pub queue: std::collections::VecDeque<(String, Vec<ExactPlacement>)>,
    /// This batch's downloads running now. All batches together run at most
    /// [`PUREREF_MAX_CONCURRENT_FETCHES`].
    pub in_flight: usize,
    /// PureRef groups not on the board yet. Each one is committed with the first nodes that use it
    /// (and their ancestors), in the same undo step, so a paste never leaves an empty group.
    pub groups: BTreeMap<String, ref_editor::Group>,
}

/// Pending URL download initiated by [`request_url`] or a web drop and awaiting `Event::File`.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingFetch {
    /// Validated `http://` or `https://` source URL.
    pub url: String,
    /// Requested fallback item kind when MIME sniffing is inconclusive.
    pub kind: Kind,
    /// Optional world coordinate target where the fetched item should land.
    pub target: Option<[f64; 2]>,
    /// Lower-priority fallback URLs tried if the primary URL fails or is not media.
    pub fallbacks: Vec<String>,
    /// Optional shared drop batch ID for packing multiple fetched items tidily at `target`.
    pub batch: Option<u64>,
    /// True after an HTML response already yielded `og:image` / page image candidates (prevents loops).
    pub og_tried: bool,
    /// True when this download (or its follow-up page-scrape downloads) must use `PUREREF_FETCH_PREFIX`
    /// so shells enforce `fetch_public_url` across redirects.
    pub public_only: bool,
    /// Bitmap or thumbnail the payload already had, placed if every URL fails.
    pub local_fallback: Option<crate::drop::FetchFallback>,
    /// Board open when the fetch was requested. A reply for another board cannot reference the blob it
    /// stored (and its placement point belongs to a board the user has left), so it is dropped instead
    /// of landing on whatever board is open now.
    pub board: Option<String>,
    /// Exact world placements of the PureRef clipboard items this download serves (skips
    /// auto-scale and `pack_centered`); empty for every other fetch.
    pub exacts: Vec<ExactPlacement>,
    /// PureRef clipboard batch ID this fetch belongs to.
    pub pureref_batch: Option<u64>,
    /// Bytes reserved from the shared PureRef budget for this download (`0` for other fetches).
    pub reserved: u64,
}

/// Shared anchor and placed item IDs for a multi-item drop that includes async URL fetches.
#[derive(Clone, Debug, PartialEq)]
pub struct DropBatch {
    /// World-space drop point around which the group is packed.
    pub target: [f64; 2],
    /// Board item IDs already placed as part of this drop batch.
    pub item_ids: Vec<String>,
}

/// Core state for media playback, replacement, URL fetches, drag-over hints, busy and updates.
#[derive(Clone, Debug, Default)]
pub struct State {
    /// Signed server notices sent by the shell; the broker already removed dismissals and hides
    /// them all while news is off.
    pub notices: Vec<crate::notice::Notice>,
    /// Notice id the banner showed at the last check, so a start or expiry boundary redraws.
    pub notice_shown: Option<String>,
    /// Open About with the update card directly after the hero (set by a notification click).
    pub about_update_first: bool,
    /// Per-item GIF and video playback state keyed by item ID.
    pub playback: BTreeMap<String, Playback>,
    /// Item ID currently open in the floating media player bar.
    pub active: Option<String>,
    /// True when selecting the GIF opened the player.
    selection_opened: bool,
    /// Unlocked selected media IDs waiting for `Event::File { purpose: "replace", .. }`.
    pub replace_targets: Vec<String>,
    /// In-flight URL downloads keyed by their `Effect::Fetch` purpose token.
    pub pending_fetches: BTreeMap<String, PendingFetch>,
    /// Active multi-item drop batches awaiting async URL downloads.
    pub drop_batches: BTreeMap<u64, DropBatch>,
    /// Active PureRef clipboard batches awaiting async URL downloads and fallback resolution.
    pub pureref_batches: BTreeMap<u64, PureRefBatch>,
    /// Bytes the active PureRef pastes may still download, shared by every batch and reset to
    /// [`PUREREF_BATCH_BYTES`] when a paste starts with no other batch active.
    pub pureref_bytes_left: u64,
    next_fetch: u64,
    next_batch: u64,
    /// Whether external files are currently being dragged over the canvas window.
    pub dragging_files: bool,
    /// Optional dragged filename preview (`first_name`, `extra_count`) shown near the drop hint.
    pub drag_preview: Option<(String, usize)>,
    /// Active background busy message shown in the top-center busy pill (`27-busy-update.html`).
    pub busy: Option<String>,
    /// "Save and update" was pressed while busy: the update runs as soon as the work finishes.
    pub update_queued: bool,
    /// Startup storage error `(title, detail)` shown with a Retry button (`27-busy-update.html`).
    pub startup_error: Option<(String, String)>,
    /// Whether the user dismissed the floating update banner with "Later".
    pub update_banner_dismissed: bool,
    /// Whether an update check was triggered manually and should surface a result toast.
    pub update_manual_check_pending: bool,
    /// Toast id of the in-progress `"Checking for updates…"` toast to replace on completion.
    pub update_checking_toast_id: Option<u64>,
    /// Device time of the next quiet automatic update check (`0` until the first tick).
    pub update_next_check_ms: u64,
}

/// Format seconds as `m:ss` (or `h:mm:ss` for clips an hour or longer).
pub fn format_time(seconds: f64) -> String {
    let total = if seconds.is_finite() && seconds > 0.0 { seconds.floor() as u64 } else { 0 };
    let hours = total / 3600;
    let mins = (total % 3600) / 60;
    let secs = total % 60;
    if hours > 0 {
        format!("{hours}:{mins:02}:{secs:02}")
    } else {
        format!("{mins}:{secs:02}")
    }
}

/// Format a playback speed multiplier for the player button.
pub fn format_speed(speed: f64) -> String {
    format!("{speed}×")
}

/// Return the next playback rate, wrapping back to the slowest rate.
pub fn next_speed(speed: f64) -> f64 {
    SPEEDS.iter().copied().find(|rate| *rate > speed).unwrap_or(SPEEDS[0])
}

/// Extract the host portion of an `http://` or `https://` URL (without port).
pub fn url_host(url: &str) -> Option<&str> {
    let trimmed = url.trim();
    let rest = trimmed
        .get(..8)
        .filter(|p| p.eq_ignore_ascii_case("https://"))
        .map(|_| &trimmed[8..])
        .or_else(|| {
            trimmed
                .get(..7)
                .filter(|p| p.eq_ignore_ascii_case("http://"))
                .map(|_| &trimmed[7..])
        })?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    let host = if let Some(ipv6) = authority.strip_prefix('[') {
        ipv6.split_once(']')?.0
    } else {
        authority.split(':').next().unwrap_or(authority)
    };
    (!host.is_empty()).then_some(host)
}

/// Format a user-facing download failure message naming the source host.
pub fn download_error(url: &str, detail: Option<&str>) -> String {
    let fallback = tr("the site");
    let host = url_host(url).unwrap_or(fallback.as_ref());
    match detail.map(str::trim).filter(|d| !d.is_empty()) {
        Some(detail) => trf("Couldn't download the image from {host} ({detail}).", &[("host", host), ("detail", detail)]),
        None => trf("Couldn't download the image from {host}.", &[("host", host)]),
    }
}

/// Validate that `raw` is a clean `http://` or `https://` URL without embedded credentials.
pub fn validate_http_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    let rest = if lower.starts_with("https://") {
        &trimmed[8..]
    } else if lower.starts_with("http://") {
        &trimmed[7..]
    } else {
        return Err(tr("Enter a valid http:// or https:// URL.").into_owned());
    };
    if rest.is_empty() || trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(tr("Enter a valid http:// or https:// URL.").into_owned());
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return Err(tr("Use an HTTP or HTTPS URL without embedded credentials.").into_owned());
    }
    let (host, port) = if let Some(ipv6) = authority.strip_prefix('[') {
        let Some((ip, suffix)) = ipv6.split_once(']') else {
            return Err(tr("Enter a valid http:// or https:// URL.").into_owned());
        };
        if ip.parse::<std::net::Ipv6Addr>().is_err() || (!suffix.is_empty() && !suffix.starts_with(':')) {
            return Err(tr("Enter a valid http:// or https:// URL.").into_owned());
        }
        (ip, suffix.strip_prefix(':'))
    } else {
        let (host, port) = authority.split_once(':').map_or((authority, None), |(h, p)| (h, Some(p)));
        if !host.chars().all(|c| c.is_alphanumeric() || matches!(c, '-' | '.')) {
            return Err(tr("Enter a valid http:// or https:// URL.").into_owned());
        }
        (host, port)
    };
    if host.is_empty() || host.starts_with('.') || host.ends_with('.')
        || port.is_some_and(|p| p.parse::<u16>().is_err())
    {
        return Err(tr("Enter a valid http:// or https:// URL.").into_owned());
    }
    Ok(trimmed.to_owned())
}

/// Check whether `url` points to a hosted video provider page (YouTube or Vimeo).
pub fn is_video_provider(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    let rest = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
        .unwrap_or("");
    let host = rest
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("")
        .strip_prefix("www.")
        .unwrap_or_else(|| {
            rest.split(['/', '?', '#']).next().unwrap_or("").split(':').next().unwrap_or("")
        });
    matches!(
        host,
        "youtube.com" | "m.youtube.com" | "youtu.be" | "youtube-nocookie.com" | "vimeo.com" | "player.vimeo.com"
    )
}

/// Normalize hosted player links exactly as Studio's `mediaUrl`; direct links return `None`.
pub fn provider_embed_url(url: &str) -> Result<Option<String>, String> {
    if !is_video_provider(url) {
        return Ok(None);
    }
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let path_query = &rest[host.len()..];
    let path = path_query.split(['?', '#']).next().unwrap_or("");
    if host.to_ascii_lowercase().contains("vimeo.com") {
        let id = path
            .trim_matches('/')
            .split('/')
            .find(|seg| !seg.is_empty() && seg.bytes().all(|b| b.is_ascii_digit()))
            .unwrap_or("");
        if id.is_empty() {
            return Err(tr("Use a Vimeo video link.").into_owned());
        }
        return Ok(Some(format!("https://player.vimeo.com/video/{id}")));
    }
    let query_id = path_query.split_once('?').and_then(|(_, query)| {
        query.split('#').next().unwrap_or("").split('&').find_map(|pair| pair.strip_prefix("v="))
    });
    let path_id = path
        .strip_prefix("/embed/")
        .or_else(|| path.strip_prefix("/shorts/"))
        .or_else(|| path.strip_prefix("/live/"));
    let id = if host.to_ascii_lowercase().starts_with("youtu.be")
        || host.to_ascii_lowercase().starts_with("www.youtu.be")
    {
        path.trim_start_matches('/').split('/').next().unwrap_or("")
    } else {
        query_id.or(path_id.map(|s| s.split('/').next().unwrap_or(""))).unwrap_or("")
    };
    if id.len() != 11 || !id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')) {
        return Err(tr("This YouTube link does not identify a video.").into_owned());
    }
    Ok(Some(format!("https://www.youtube-nocookie.com/embed/{id}")))
}

/// Build a hosted video embed node centered at `center`.
pub(crate) fn make_embed_node(id: &str, embed_url: &str, center: [f64; 2]) -> Node {
    let mut node = library::item(
        id,
        Kind::Embed,
        center[0] - EMBED_WIDTH / 2.0,
        center[1] - EMBED_HEIGHT / 2.0,
    );
    node.width = EMBED_WIDTH;
    node.height = EMBED_HEIGHT;
    node.name = url_filename(embed_url);
    node.url = Some(embed_url.to_owned());
    node
}

/// Reject media payloads larger than [`library::MAX_MEDIA_FILE_BYTES`].
pub fn validate_media_size(bytes_len: u64) -> Result<(), String> {
    if bytes_len > library::MAX_MEDIA_FILE_BYTES {
        Err(tr("This media file is too large to import (max 512 MB).").into_owned())
    } else {
        Ok(())
    }
}

pub(crate) fn is_fetching_busy(core: &Core) -> bool {
    core.media
        .busy
        .as_deref()
        .is_some_and(|b| b == "Fetching media…" || b == tr("Fetching media…").as_ref())
}

/// Read the playback state for `id`, if one has been initialized.
pub fn playback<'a>(core: &'a Core, id: &str) -> Option<&'a Playback> {
    core.media.playback.get(id)
}

/// Whether the `autoplayMedia` setting is enabled.
pub fn autoplay(core: &Core) -> bool {
    core.settings.get("autoplayMedia") != Some(&settings::Value::Bool(false))
}

/// Start muted autoplay for newly opened or added GIF/video items when `autoplayMedia` is enabled.
pub fn start_autoplay(core: &mut Core, only_ids: Option<&[String]>) -> Vec<Effect> {
    if !autoplay(core) {
        return Vec::new();
    }
    let targets: Vec<(String, Option<f64>)> = {
        let Some(board) = core.board.as_ref() else { return Vec::new() };
        board
            .items()
            .into_iter()
            .filter(|it| matches!(it.kind, Kind::Gif | Kind::Video) && it.asset.is_some())
            .filter(|it| only_ids.is_none_or(|ids| ids.iter().any(|id| id == &it.id)))
            .filter(|it| !core.media.playback.contains_key(&it.id))
            .map(|it| {
                let dur = it
                    .asset
                    .as_deref()
                    .and_then(|hash| core.library.assets.get(hash))
                    .and_then(|asset| asset.duration);
                (it.id.clone(), dur)
            })
            .collect()
    };
    let mut effects = Vec::new();
    for (id, dur) in targets {
        let pb = Playback {
            playing: true,
            duration: dur.unwrap_or(0.0),
            muted: true,
            auto_muted: true,
            ..Playback::default()
        };
        effects.push(pb.effect(&id));
        core.media.playback.insert(id, pb);
    }
    effects
}

/// Apply a live change to the `autoplayMedia` setting on every GIF/video item of the open board.
pub fn apply_autoplay_setting(core: &mut Core) -> Vec<Effect> {
    let want_play = autoplay(core);
    let targets: Vec<(String, Option<f64>)> = {
        let Some(board) = core.board.as_ref() else { return Vec::new() };
        board
            .items()
            .into_iter()
            .filter(|it| matches!(it.kind, Kind::Gif | Kind::Video) && it.asset.is_some())
            .map(|it| {
                let dur = it
                    .asset
                    .as_deref()
                    .and_then(|hash| core.library.assets.get(hash))
                    .and_then(|asset| asset.duration);
                (it.id.clone(), dur)
            })
            .collect()
    };
    let mut effects = Vec::new();
    for (id, dur) in targets {
        if want_play {
            let pb = core.media.playback.entry(id.clone()).or_insert_with(|| Playback {
                duration: dur.unwrap_or(0.0),
                muted: true,
                auto_muted: true,
                ..Playback::default()
            });
            if !pb.playing {
                pb.playing = true;
                effects.push(pb.effect(&id));
            }
        } else if let Some(pb) = core.media.playback.get_mut(&id)
            && pb.playing
        {
            pb.playing = false;
            effects.push(pb.effect(&id));
        }
    }
    effects
}

/// Return the single selected GIF or animated WebP.
pub(crate) fn selected_gif(core: &Core) -> Option<&str> {
    let [id] = core.selection() else { return None };
    core.board.as_ref()?.get(id).filter(|item| item.kind == Kind::Gif)?;
    Some(id)
}

/// Show the shared player for a newly selected GIF, preserving its playback state.
pub(crate) fn sync_player_selection(core: &mut Core, previous: Option<&str>, effects: &mut Vec<Effect>) {
    let selected = selected_gif(core);
    if selected == previous || selected.is_some() && selected == core.media.active.as_deref() {
        return;
    }
    if let Some(id) = selected.map(str::to_owned) {
        let playback = core.media.playback.entry(id.clone()).or_default();
        effects.push(playback.effect(&id));
        core.media.active = Some(id);
        core.media.selection_opened = true;
        effects.push(Effect::View);
    } else if core.media.selection_opened {
        core.media.active = None;
        core.media.selection_opened = false;
        effects.push(Effect::View);
    }
}

/// Open `id` in the floating media player bar and start playback.
pub fn open(core: &mut Core, id: &str) -> Vec<Effect> {
    let Some(item) = core.board.as_ref().and_then(|b| b.get(id)).cloned() else {
        return Vec::new();
    };
    if item.kind == Kind::Embed {
        if let Some(url) = item.url.as_deref() && let Ok(valid) = validate_http_url(url) {
            return vec![Effect::OpenUrl(valid)];
        }
        return Vec::new();
    }
    if !matches!(item.kind, Kind::Gif | Kind::Video) {
        return Vec::new();
    }
    let mut effects = Vec::new();
    if let Some(prev_id) = core.media.active.clone() && prev_id != id {
        if let Some(prev) = core.media.playback.get_mut(&prev_id) && prev.playing {
            prev.playing = false;
            effects.push(prev.effect(&prev_id));
        }
    }
    let asset_duration = item
        .asset
        .as_deref()
        .and_then(|hash| core.library.assets.get(hash))
        .and_then(|asset| asset.duration);
    let pb = core.media.playback.entry(id.to_owned()).or_insert_with(|| Playback {
        muted: item.kind != Kind::Video,
        ..Playback::default()
    });
    pb.playing = true;
    if pb.auto_muted && item.kind == Kind::Video {
        pb.muted = false;
    }
    pb.auto_muted = false;
    if pb.duration <= 0.0 && let Some(dur) = asset_duration {
        pb.duration = dur;
    }
    core.media.active = Some(id.to_owned());
    core.media.selection_opened = false;
    effects.push(pb.effect(id));
    effects.push(Effect::View);
    effects
}

/// Toggle play/pause for `id`, opening it in the player bar when not yet active.
pub fn toggle(core: &mut Core, id: &str) -> Vec<Effect> {
    if core.media.active.as_deref() != Some(id) {
        return open(core, id);
    }
    let is_gif = core.board.as_ref().and_then(|b| b.get(id)).is_some_and(|it| it.kind == Kind::Gif);
    let Some(pb) = core.media.playback.get_mut(id) else {
        return open(core, id);
    };
    pb.playing = !pb.playing;
    let at_end = if is_gif {
        pb.duration > 1.0 && pb.time >= pb.duration - 1.0
    } else {
        pb.duration > 0.0 && pb.time >= pb.duration - 0.05
    };
    let effect = if pb.playing && at_end {
        pb.time = 0.0;
        pb.seek_effect(id, 0.0)
    } else {
        pb.effect(id)
    };
    vec![effect, Effect::View]
}

/// Seek in seconds for a video, or pause a GIF on the nearest frame.
pub fn seek(core: &mut Core, id: &str, time: f64) -> Vec<Effect> {
    if !time.is_finite() {
        return Vec::new();
    }
    let is_gif = core.board.as_ref().and_then(|b| b.get(id)).is_some_and(|it| it.kind == Kind::Gif);
    let pb = core.media.playback.entry(id.to_owned()).or_default();
    if is_gif {
        pb.playing = false;
    }
    let limit = if is_gif && pb.duration > 0.0 { (pb.duration - 1.0).max(0.0) } else { pb.duration };
    let target = if is_gif { time.round() } else { time };
    pb.time = if pb.duration > 0.0 { target.clamp(0.0, limit) } else { target.max(0.0) };
    vec![pb.seek_effect(id, pb.time), Effect::View]
}

/// Restart `id` from time/frame zero while preserving its playing state.
pub fn restart(core: &mut Core, id: &str) -> Vec<Effect> {
    let pb = core.media.playback.entry(id.to_owned()).or_default();
    pb.time = 0.0;
    vec![pb.seek_effect(id, 0.0), Effect::View]
}

/// Toggle looping playback for `id`.
pub fn toggle_loop(core: &mut Core, id: &str) -> Vec<Effect> {
    let pb = core.media.playback.entry(id.to_owned()).or_default();
    pb.looping = !pb.looping;
    vec![pb.effect(id), Effect::View]
}

/// Toggle mute for `id`, restoring full volume if unmuting from zero.
pub fn toggle_mute(core: &mut Core, id: &str) -> Vec<Effect> {
    let pb = core.media.playback.entry(id.to_owned()).or_default();
    pb.muted = !pb.muted;
    pb.auto_muted = false;
    if !pb.muted && pb.volume <= 0.0 {
        pb.volume = 1.0;
    }
    vec![pb.effect(id), Effect::View]
}

/// Set audio volume for `id` in `0.0..=1.0`, muting when zero.
pub fn set_volume(core: &mut Core, id: &str, volume: f64) -> Vec<Effect> {
    if !volume.is_finite() {
        return Vec::new();
    }
    let pb = core.media.playback.entry(id.to_owned()).or_default();
    pb.volume = volume.clamp(0.0, 1.0);
    pb.muted = pb.volume <= 0.0;
    pb.auto_muted = false;
    vec![pb.effect(id), Effect::View]
}

/// Cycle playback speed for `id` through the supported rates.
pub fn cycle_speed(core: &mut Core, id: &str) -> Vec<Effect> {
    let pb = core.media.playback.entry(id.to_owned()).or_default();
    pb.speed = next_speed(pb.speed);
    vec![pb.effect(id), Effect::View]
}

/// Stop the active media item and dismiss the floating player bar.
pub fn stop(core: &mut Core) -> Vec<Effect> {
    core.media.selection_opened = false;
    let Some(id) = core.media.active.take() else {
        return Vec::new();
    };
    let mut effects = Vec::new();
    if let Some(pb) = core.media.playback.get_mut(&id) {
        pb.playing = false;
        effects.push(pb.effect(&id));
    }
    effects.push(Effect::View);
    effects
}

/// Record playback time, duration and playing state reported by the shell's media decoder.
pub fn sync_progress(core: &mut Core, id: &str, playing: bool, time: f64, duration: f64) -> Vec<Effect> {
    if !core.board.as_ref().and_then(|b| b.get(id))
        .is_some_and(|it| matches!(it.kind, Kind::Gif | Kind::Video))
    {
        return Vec::new();
    }
    let pb = core.media.playback.entry(id.to_owned()).or_default();
    pb.playing = playing;
    if duration.is_finite() && duration > 0.0 {
        pb.duration = duration;
    }
    if time.is_finite() && time >= 0.0 {
        pb.time = if pb.duration > 0.0 { time.min(pb.duration) } else { time };
    }
    vec![Effect::View]
}

/// Stop all decoders and discard pending file operations when changing boards.
pub fn reset(core: &mut Core) -> Vec<Effect> {
    let effects = core.media.playback.iter().map(|(id, pb)| {
        let mut stopped = pb.clone();
        stopped.playing = false;
        stopped.effect(id)
    }).collect();
    core.media.playback.clear();
    core.media.active = None;
    core.media.selection_opened = false;
    core.media.replace_targets.clear();
    core.media.pending_fetches.clear();
    core.media.drop_batches.clear();
    // Abandoned PureRef pastes (and the composite each holds) must not outlive the board.
    core.media.pureref_batches.clear();
    core.sync.import_media.fetching = None;
    if is_fetching_busy(core) {
        core.media.busy = None;
    }
    if core.media.update_queued {
        core.media.update_queued = false;
        if let settings::UpdateStatus::Restarting { version, notes } = core.settings.update_status() {
            core.settings.set_update_status(settings::UpdateStatus::Ready { version: version.clone(), notes: notes.clone() });
        }
    }
    effects
}

/// Stop decoders and drop playback state for removed items or items that are no longer GIF/video.
pub fn prune(core: &mut Core) -> Vec<Effect> {
    let removed: Vec<String> = core.media.playback.keys().filter(|id| {
        !core.board.as_ref().and_then(|b| b.get(id))
            .is_some_and(|it| matches!(it.kind, Kind::Gif | Kind::Video))
    }).cloned().collect();
    let mut effects = Vec::new();
    for id in removed {
        if let Some(mut pb) = core.media.playback.remove(&id) {
            pb.playing = false;
            effects.push(pb.effect(&id));
        }
    }
    if core.media.active.as_deref().is_some_and(|id| !core.media.playback.contains_key(id)) {
        core.media.active = None;
        core.media.selection_opened = false;
        effects.push(Effect::View);
    }
    effects
}

/// Whether a fetch `purpose` is a plain URL import (not a PureRef clipboard download), so the opt-in
/// auto-optimize rules apply to its bytes.
pub fn fetch_imports_media(purpose: &str) -> bool {
    purpose.starts_with("media-url:") && !purpose.starts_with(PUREREF_FETCH_PREFIX)
}

/// Start a replace-media pick flow (`PickFile { purpose: "replace", .. }`) for unlocked selected media.
pub fn start_replace(core: &mut Core) -> Vec<Effect> {
    if sync::read_only(core) {
        return vec![Effect::Error(tr("You have view access to this board.").into_owned())];
    }
    let Some(board) = core.board.as_ref() else {
        return Vec::new();
    };
    let targets: Vec<String> = core
        .selection
        .iter()
        .filter_map(|id| board.get(id))
        .filter(|it| !it.locked && matches!(it.kind, Kind::Image | Kind::Gif | Kind::Video | Kind::Embed))
        .map(|it| it.id.clone())
        .collect();
    if targets.is_empty() {
        return Vec::new();
    }
    core.media.replace_targets = targets;
    vec![Effect::PickFile {
        purpose: "replace".into(),
        extensions: MEDIA_EXTENSIONS.iter().map(|ext| (*ext).into()).collect(),
    }]
}

/// Replace queued (or selected) unlocked media items with a local file in a single undo step.
pub fn replace_with_file(core: &mut Core, name: &str, bytes: Vec<u8>) -> Vec<Effect> {
    replace_with(core, name, |core| {
        library::validate_media_bytes(core, &bytes).map_err(anyhow::Error::msg)?;
        library::store_blob(core, name, &bytes)
    })
}

/// Like [`replace_with_file`] for a picked file the shell already stored and primed under `hash`
/// (`Core::prime_media`), so its bytes never cross into the core.
pub fn replace_with_prepared(core: &mut Core, name: &str, hash: &str) -> Vec<Effect> {
    replace_with(core, name, |core| {
        let supported = core.library.primed.get(hash).is_some_and(|meta| library::is_supported_media_mime(&meta.mime));
        ensure!(supported, "{}", tr("Unsupported media format"));
        library::store_primed_blob(core, name, hash, false).map_err(anyhow::Error::msg)
    })
}

fn replace_with(
    core: &mut Core,
    name: &str,
    store: impl FnOnce(&mut Core) -> Result<library::Asset>,
) -> Vec<Effect> {
    let target_ids = std::mem::take(&mut core.media.replace_targets);
    if target_ids.is_empty() {
        return Vec::new();
    }
    let result = (|| -> Result<Vec<Effect>> {
        ensure!(!sync::read_only(core), "{}", tr("You have view access to this board."));
        ensure!(core.board.is_some(), "{}", tr("Open a board before replacing media."));
        let asset = store(core)?;
        let kind = asset.kind();
        let updated: Vec<Node> = {
            let board = core.board.as_ref().unwrap();
            target_ids
                .iter()
                .filter_map(|id| board.get(id).cloned())
                .filter(|it| !it.locked && matches!(it.kind, Kind::Image | Kind::Gif | Kind::Video | Kind::Embed))
                .map(|mut it| {
                    let cx = it.x + it.width / 2.0;
                    let cy = it.y + it.height / 2.0;
                    let w = it.width;
                    let h = (w * asset.height) / asset.width.max(1.0);
                    it.kind = kind;
                    it.name = name.into();
                    it.asset = Some(asset.id.clone());
                    it.linked_image = None;
                    it.url = None;
                    it.crop = None;
                    it.x = cx - w / 2.0;
                    it.y = cy - h / 2.0;
                    it.width = w;
                    it.height = h;
                    it
                })
                .collect()
        };
        if updated.is_empty() {
            return Ok(Vec::new());
        }
        let mut effects = Vec::new();
        if core.media.active.as_deref().is_some_and(|id| updated.iter().any(|it| it.id == id)) {
            effects.extend(stop(core));
        }
        for it in &updated {
            core.media.playback.remove(&it.id);
        }
        effects.extend(core.commit_board(Command::Put { items: updated }));
        effects.push(Effect::Notice(tr("Media replaced").into_owned()));
        Ok(effects)
    })();
    result.unwrap_or_else(|e| vec![Effect::Error(e.to_string())])
}

/// Register a multi-item drop batch so async URL fetches pack tidily around `target`.
pub(crate) fn begin_drop_batch(core: &mut Core, target: [f64; 2], item_ids: Vec<String>) -> u64 {
    core.media.next_batch = core.media.next_batch.wrapping_add(1).max(1);
    let id = core.media.next_batch;
    core.media.drop_batches.insert(id, DropBatch { target, item_ids });
    id
}

fn prune_finished_batch(core: &mut Core, batch: Option<u64>) {
    if let Some(batch_id) = batch
        && !core.media.pending_fetches.values().any(|p| p.batch == Some(batch_id))
    {
        core.media.drop_batches.remove(&batch_id);
    }
}

fn try_fallback_fetch(core: &mut Core, mut pending: PendingFetch) -> Option<Vec<Effect>> {
    while !pending.fallbacks.is_empty() {
        let next_raw = pending.fallbacks.remove(0);
        let Ok(next_url) = validate_http_url(&next_raw) else { continue };
        if let Ok(Some(embed)) = provider_embed_url(&next_url) {
            let target = pending.target.unwrap_or_else(|| core.camera.to_world(core.viewport_center()));
            let Some(board) = core.board.as_mut() else { return Some(Vec::new()) };
            let mut node = make_embed_node(&board.new_id(), &embed, target);
            node.z = board.items().iter().map(|n| n.z).fold(0.0f64, f64::max) + 1.0;
            let fx = place_fetched_node(core, node, pending.target, pending.batch);
            prune_finished_batch(core, pending.batch);
            return Some(fx);
        }
        let hint = crate::drop::hint_kind_for_url(&next_url);
        if let Ok(fx) = request_url_inner(
            core,
            &next_url,
            hint,
            pending.target,
            pending.fallbacks,
            pending.batch,
            pending.og_tried,
            pending.public_only,
            pending.local_fallback,
        ) {
            return Some(fx);
        }
        return None;
    }
    None
}

/// Whether newly placed media items should use nearest-neighbour sampling (`defaultImageSampling == "nearest"`).
pub(crate) fn default_nearest_sampling(core: &Core) -> bool {
    core.settings.get("defaultImageSampling") == Some(&settings::Value::Text("nearest".into()))
}

/// Whether newly dropped/fetched media items should be selected (`selectNewImages`, default `true`).
pub(crate) fn select_new_images(core: &Core) -> bool {
    core.settings.get("selectNewImages") != Some(&settings::Value::Bool(false))
}

/// Whether newly dropped/fetched multi-image batches should pack automatically (`packNewImages`, default `true`).
pub(crate) fn pack_new_images(core: &Core) -> bool {
    core.settings.get("packNewImages") != Some(&settings::Value::Bool(false))
}

/// Configured packing order for new images (`packNewBy`: `"optimal" | "name" | "path" | "order"`).
pub(crate) fn pack_new_by(core: &Core) -> &str {
    match core.settings.get("packNewBy") {
        Some(settings::Value::Text(mode)) => mode.as_str(),
        _ => "optimal",
    }
}

/// Pack newly added nodes according to `packNewImages` and `packNewBy`, or center each at `target`.
pub(crate) fn pack_or_center_new_nodes(core: &Core, items: &mut [Node], target: [f64; 2], gap: f64) {
    if items.is_empty() {
        return;
    }
    if !pack_new_images(core) || items.len() == 1 {
        for item in items {
            item.x = target[0] - item.width / 2.0;
            item.y = target[1] - item.height / 2.0;
        }
        return;
    }
    let layout = match pack_new_by(core) {
        "name" => Some(crate::arrange::Layout::Name),
        "path" => Some(crate::arrange::Layout::Path),
        "order" => Some(crate::arrange::Layout::Order),
        _ => None,
    };
    if let Some(mode) = layout {
        let refs: Vec<&Node> = items.iter().collect();
        let packed = crate::arrange::apply(&refs, mode, None, 1);
        if packed.len() == items.len() {
            let mut min_x = f64::INFINITY;
            let mut min_y = f64::INFINITY;
            let mut max_x = f64::NEG_INFINITY;
            let mut max_y = f64::NEG_INFINITY;
            for node in &packed {
                let b = crate::arrange::bounds(node);
                min_x = min_x.min(b[0]);
                min_y = min_y.min(b[1]);
                max_x = max_x.max(b[0] + b[2]);
                max_y = max_y.max(b[1] + b[3]);
            }
            let dx = target[0] - (min_x + max_x) / 2.0;
            let dy = target[1] - (min_y + max_y) / 2.0;
            for (slot, mut node) in items.iter_mut().zip(packed) {
                node.x += dx;
                node.y += dy;
                *slot = node;
            }
            return;
        }
    }
    crate::arrange::pack_centered(items, target, gap);
}

fn place_fetched_node(
    core: &mut Core,
    mut node: Node,
    target: Option<[f64; 2]>,
    batch: Option<u64>,
) -> Vec<Effect> {
    let center = target.unwrap_or_else(|| core.camera.to_world(core.viewport_center()));
    let mut to_put = Vec::new();
    let mut selection = vec![node.id.clone()];
    if let Some(batch_id) = batch
        && let Some(group) = core.media.drop_batches.get(&batch_id).cloned()
    {
        let mut existing: Vec<Node> = core
            .board
            .as_ref()
            .map(|b| group.item_ids.iter().filter_map(|id| b.get(id).cloned()).collect())
            .unwrap_or_default();
        // One common scale for the whole batch so relative sizes survive a low zoom.
        let sizes: Vec<(f64, f64)> = existing
            .iter()
            .chain(std::iter::once(&node))
            .filter(|n| matches!(n.kind, Kind::Image | Kind::Gif | Kind::Video) && n.asset.is_some())
            .map(|n| native_media_size(core, n))
            .collect();
        let scale = placement_scale(core, &sizes);
        for item in &mut existing {
            scale_media_node(core, item, scale);
        }
        scale_media_node(core, &mut node, scale);
        if let Some(group) = core.media.drop_batches.get_mut(&batch_id) {
            group.item_ids.push(node.id.clone());
        }
        let anchor = group.target;
        if pack_new_images(core) {
            to_put = existing;
            to_put.push(node);
            let gap = f64::from(crate::theme::ARRANGE_GAP) / core.camera.zoom.max(1e-6);
            pack_or_center_new_nodes(core, &mut to_put, anchor, gap);
            selection = to_put.iter().map(|n| n.id.clone()).collect();
        } else {
            node.x = anchor[0] - node.width / 2.0;
            node.y = anchor[1] - node.height / 2.0;
            to_put.push(node);
        }
    } else {
        let scale = placement_scale(core, &[native_media_size(core, &node)]);
        scale_media_node(core, &mut node, scale);
        node.x = center[0] - node.width / 2.0;
        node.y = center[1] - node.height / 2.0;
        to_put.push(node);
    }
    let select = select_new_images(core);
    let Some(board) = core.board.as_mut() else { return Vec::new() };
    match board.commit(Command::Put { items: to_put }) {
        Ok(change) => {
            core.library.dirty = true;
            let mut effects = vec![
                Effect::Items { changed: change.changed, deleted: change.deleted },
            ];
            if select {
                core.selection = selection;
                effects.push(Effect::Selection);
            }
            effects.push(Effect::View);
            effects
        }
        Err(err) => vec![Effect::Error(err.to_string()), Effect::View],
    }
}

/// Validate a direct public `http://` or `https://` media URL and ask the shell to fetch it via
/// [`Effect::Fetch`]. Like every URL fetch it is public-only ([`PUBLIC_FETCH_PREFIX`]): a link that
/// merely looks like an image may still serve HTML that is scraped and followed.
pub fn request_url(core: &mut Core, raw_url: &str, kind: Kind) -> Result<Vec<Effect>, String> {
    let valid = validate_public_http_url(raw_url)?;
    let mut expanded = crate::drop::expand_high_res_urls(&valid);
    let primary = if expanded.is_empty() { valid } else { expanded.remove(0) };
    request_url_with_options(core, &primary, kind, None, expanded, None)
}

/// Validate a public `http://` or `https://` page URL and ask the shell to fetch it via
/// [`Effect::Fetch`] using [`PUBLIC_FETCH_PREFIX`] so desktop enforces `fetch_public_url`.
pub fn request_page_url(core: &mut Core, raw_url: &str, kind: Kind) -> Result<Vec<Effect>, String> {
    let valid = validate_public_http_url(raw_url)?;
    let mut expanded = crate::drop::expand_high_res_urls(&valid);
    let primary = if expanded.is_empty() { valid } else { expanded.remove(0) };
    request_url_inner(core, &primary, kind, None, expanded, None, false, true, None)
}

/// Fetch multiple selected image URLs discovered from a page, each prefixed with
/// [`PUREREF_FETCH_PREFIX`] so desktop enforces `fetch_public_url` on every redirect hop.
pub fn request_page_batch(core: &mut Core, urls: Vec<String>, target: Option<[f64; 2]>) -> Vec<Effect> {
    if sync::read_only(core) {
        return vec![Effect::Error(tr("You have view access to this board.").into_owned())];
    }
    if core.board.is_none() {
        return vec![Effect::Error(tr("Open a board before adding media.").into_owned())];
    }
    let valid: Vec<String> = urls
        .into_iter()
        .filter_map(|u| validate_public_http_url(&u).ok())
        .collect();
    if valid.is_empty() {
        return Vec::new();
    }
    let anchor = target.unwrap_or_else(|| core.camera.to_world(core.viewport_center()));
    let batch_id = if valid.len() > 1 {
        Some(begin_drop_batch(core, anchor, Vec::new()))
    } else {
        None
    };
    let mut effects = Vec::new();
    for url in valid {
        let mut chain = crate::drop::expand_high_res_urls(&url);
        let primary = if chain.is_empty() { url } else { chain.remove(0) };
        let hint = crate::drop::hint_kind_for_url(&primary);
        match request_url_inner(core, &primary, hint, Some(anchor), chain, batch_id, true, true, None) {
            Ok(fx) => effects.extend(fx),
            Err(err) => effects.push(Effect::Error(err)),
        }
    }
    effects
}

/// Validate a direct `http://` or `https://` media URL with optional drop point, fallbacks, and batch.
pub(crate) fn request_url_with_options(
    core: &mut Core,
    raw_url: &str,
    kind: Kind,
    target: Option<[f64; 2]>,
    fallbacks: Vec<String>,
    batch: Option<u64>,
) -> Result<Vec<Effect>, String> {
    request_url_inner(core, raw_url, kind, target, fallbacks, batch, false, true, None)
}

/// Like [`request_url_with_options`], keeping thumbnail bytes to place when every URL fails.
pub(crate) fn request_url_with_fallback(
    core: &mut Core,
    raw_url: &str,
    kind: Kind,
    target: Option<[f64; 2]>,
    fallbacks: Vec<String>,
    batch: Option<u64>,
    local_fallback: Option<crate::drop::FetchFallback>,
) -> Result<Vec<Effect>, String> {
    request_url_inner(core, raw_url, kind, target, fallbacks, batch, false, true, local_fallback)
}

#[allow(clippy::too_many_arguments)]
fn request_url_inner(
    core: &mut Core,
    raw_url: &str,
    kind: Kind,
    target: Option<[f64; 2]>,
    fallbacks: Vec<String>,
    batch: Option<u64>,
    og_tried: bool,
    public_only: bool,
    local_fallback: Option<crate::drop::FetchFallback>,
) -> Result<Vec<Effect>, String> {
    let url = if public_only {
        validate_public_http_url(raw_url)?
    } else {
        validate_http_url(raw_url)?
    };
    if sync::read_only(core) {
        return Err(tr("You have view access to this board.").into_owned());
    }
    if core.board.is_none() {
        return Err(tr("Open a board before adding media.").into_owned());
    }
    core.media.next_fetch = core.media.next_fetch.wrapping_add(1).max(1);
    let purpose = if public_only {
        format!("{PUBLIC_FETCH_PREFIX}{}", core.media.next_fetch)
    } else {
        format!("media-url:{}", core.media.next_fetch)
    };
    core.media.pending_fetches.insert(
        purpose.clone(),
        PendingFetch {
            url: url.clone(),
            kind,
            target,
            fallbacks,
            batch,
            og_tried,
            public_only,
            local_fallback,
            board: core.board_id.clone(),
            exacts: Vec::new(),
            pureref_batch: None,
            reserved: 0,
        },
    );
    core.media.busy = Some(tr("Fetching media…").into_owned());
    Ok(vec![Effect::Fetch { url, purpose }, Effect::View])
}

/// Most PureRef clipboard downloads that run at the same time, across every active paste.
pub const PUREREF_MAX_CONCURRENT_FETCHES: usize = 6;
/// Total downloaded bytes one PureRef paste may take; later sources fall back once it is spent.
pub const PUREREF_BATCH_BYTES: u64 = 768 * 1024 * 1024;
/// Largest single PureRef clipboard download the shell keeps.
pub const PUREREF_FETCH_MAX_BYTES: u64 = 128 * 1024 * 1024;
/// `Effect::Fetch` purpose prefix of PureRef clipboard downloads. Shells fetch these as automatic,
/// untrusted requests: public http(s) destinations only, checked again at every redirect and on
/// every resolved address, capped at [`PUREREF_FETCH_MAX_BYTES`]. A `:{w}x{h}` suffix names the
/// pixel size PureRef recorded (see [`pureref_fetch_expectation`]).
pub const PUREREF_FETCH_PREFIX: &str = "media-url:pureref:";
/// `Effect::Fetch` purpose prefix of every other URL download (dropped/pasted links, Add Media URL,
/// page scrapes). The URL may be a page in disguise that is scraped and followed, so shells fetch it
/// like [`PUREREF_FETCH_PREFIX`] (public hosts only, re-checked at every redirect hop) but keep any
/// supported media up to their normal size cap.
pub const PUBLIC_FETCH_PREFIX: &str = "media-url:public:";

/// Whether a fetch purpose must use the shell's public-only fetcher (see [`PUBLIC_FETCH_PREFIX`]).
pub fn is_public_fetch(purpose: &str) -> bool {
    purpose.starts_with(PUBLIC_FETCH_PREFIX) || purpose.starts_with(PUREREF_FETCH_PREFIX)
}

/// What a PureRef clipboard download must be before a shell stores it: `None` for any other
/// fetch, `Some(None)` for an image of any size, `Some(Some((w, h)))` for an image of that size.
pub fn pureref_fetch_expectation(purpose: &str) -> Option<Option<(u32, u32)>> {
    let rest = purpose.strip_prefix(PUREREF_FETCH_PREFIX)?;
    Some(rest.split_once(':').and_then(|(_, dims)| {
        let (w, h) = dims.split_once('x')?;
        Some((w.parse().ok()?, h.parse().ok()?))
    }))
}

/// Whether `ip` is a globally routable unicast address an automatic fetch may connect to.
///
/// IPv4 refuses every special-purpose block (RFC 6890 registry: private, loopback, link-local,
/// CGNAT, benchmarking, documentation, 6to4 relay, reserved). IPv6 accepts only global unicast
/// `2000::/3` and refuses its special blocks (`2001::/23` IETF assignments incl. Teredo and
/// benchmarking, `2001:db8::/32` and `3fff::/20` documentation, `2002::/16` 6to4); IPv4-mapped
/// addresses are judged as IPv4.
pub fn is_public_ip(ip: std::net::IpAddr) -> bool {
    use std::net::IpAddr;
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, c, _] = v4.octets();
            !(v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || v4.is_documentation()
                || a == 0
                || (a == 100 && (64..128).contains(&b)) // CGNAT 100.64/10
                || (a == 192 && b == 0 && c == 0) // IETF protocol assignments
                || (a == 192 && b == 88 && c == 99) // 6to4 relay anycast
                || (a == 198 && (b == 18 || b == 19)) // benchmarking 198.18/15
                || a >= 240) // reserved 240/4
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_public_ip(IpAddr::V4(v4));
            }
            let seg = v6.segments();
            (seg[0] & 0xe000) == 0x2000 // global unicast 2000::/3
                && !((seg[0] == 0x2001 && seg[1] < 0x0200) // IETF special 2001::/23
                    || (seg[0] == 0x2001 && seg[1] == 0x0db8) // documentation
                    || seg[0] == 0x2002 // 6to4 embeds IPv4
                    || (seg[0] & 0xfff0) == 0x3ff0) // documentation 3fff::/20
        }
    }
}

/// Validate an automatic (not user-typed) download URL and return its canonical form, the exact
/// URL the shell must request. [`validate_http_url`] runs first; the URL is then parsed and
/// normalised by the WHATWG `url` parser (the one reqwest uses), so the host checked here is the
/// host connected to: IP literals in any notation (`127.1`, `0x7f.1`, full-width digits) become
/// addresses and must be public; names must be fully qualified and not a local-only suffix. The
/// shell still filters every resolved address, since a public name can point inward.
pub fn validate_public_http_url(raw: &str) -> Result<String, String> {
    let checked = validate_http_url(raw)?;
    let refuse = || tr("Only public http:// and https:// URLs can be fetched automatically.").into_owned();
    let url = url::Url::parse(&checked).map_err(|_| refuse())?;
    if !matches!(url.scheme(), "http" | "https") || !url.username().is_empty() || url.password().is_some() {
        return Err(refuse());
    }
    let public = match url.host() {
        Some(url::Host::Ipv4(v4)) => is_public_ip(v4.into()),
        Some(url::Host::Ipv6(v6)) => is_public_ip(v6.into()),
        Some(url::Host::Domain(host)) => {
            let host = host.trim_end_matches('.');
            const LOCAL_SUFFIXES: &[&str] =
                &["localhost", "local", "internal", "intranet", "lan", "home", "corp", "home.arpa", "localdomain"];
            let last = host.rsplit('.').next().unwrap_or("");
            host.contains('.')
                && !last.is_empty()
                && !last.chars().all(|c| c.is_ascii_digit())
                && !LOCAL_SUFFIXES.iter().any(|s| host == *s || host.ends_with(&format!(".{s}")))
        }
        None => false,
    };
    if public { Ok(url.into()) } else { Err(refuse()) }
}

fn node_from_exact_placement(
    id: String,
    asset: library::Asset,
    url: Option<String>,
    exact: &ExactPlacement,
) -> Node {
    let kind = if asset.kind() == Kind::Gif { Kind::Gif } else { Kind::Image };
    let mut node = library::item(&id, kind, exact.x, exact.y);
    node.width = exact.width.max(1.0);
    node.height = exact.height.max(1.0);
    node.z = exact.z;
    node.opacity = exact.opacity.clamp(0.0, 1.0);
    node.name = exact.name.clone();
    node.group = exact.group.clone();
    node.asset = Some(asset.id);
    node.url = url;
    node.rotation = exact.rotation;
    node.flip_x = exact.flip_x;
    node.flip_y = exact.flip_y;
    node.crop = exact.crop;
    if let Some(mask) = &exact.crop_mask {
        node.crop_shape = ref_editor::CropShape::Lasso;
        node.crop_mask = Some(mask.clone());
    }
    node
}

/// Whether a stored asset is the image PureRef recorded: a thumbnail or a replaced file with other
/// pixel dimensions would be stretched to the board size and must take the fallback instead.
fn matches_expected(exact: &ExactPlacement, width: f64, height: f64) -> bool {
    exact.expected.is_none_or(|(w, h)| f64::from(w) == width && f64::from(h) == height)
}

/// Whether downloaded media may back the items of one PureRef download: an image (never a video),
/// within its reserved bytes, of the size PureRef recorded.
fn pureref_media_fits(exacts: &[ExactPlacement], mime: &str, width: f64, height: f64, size: u64, reserved: u64) -> bool {
    size <= reserved
        && library::is_supported_image_mime(mime)
        && exacts.iter().all(|e| matches_expected(e, width, height))
}

/// A mirror decomposes as a horizontal flip plus a rotation (`Aff::parts`), so a vertical flip
/// arrives as `flip_x` at 180°. Both are the same picture about the item's centre: report one flip
/// at 180° as the other flip at 0°, so a mirrored item stays upright (and can be cut from the
/// composite).
fn upright_flips(rotation: f64, flip_x: bool, flip_y: bool) -> (f64, bool, bool) {
    let r = rotation.rem_euclid(360.0);
    if flip_x != flip_y && (r - 180.0).abs() < 0.01 { (0.0, !flip_x, !flip_y) } else { (rotation, flip_x, flip_y) }
}

/// Apply a parsed PureRef clipboard scene at `target`, preserving exact relative positions,
/// on-board sizes, rotation, flip, crop (rectangle or lasso), opacity, z-order and groups.
///
/// Only `http(s)` sources are used: a file path in the payload is ignored, since any app can write
/// this clipboard format. Each distinct URL is downloaded once for every item that shows it; all
/// pastes together run at most [`PUREREF_MAX_CONCURRENT_FETCHES`] downloads within one shared
/// [`PUREREF_BATCH_BYTES`] budget. Items that cannot be placed exactly take the composite fallback.
pub(crate) fn apply_pureref_clipboard(
    core: &mut Core,
    scene: ref_pur::ClipboardScene,
    composite: Option<crate::drop::DropFile>,
    target: [f64; 2],
    base_z: &mut f64,
) -> Vec<Effect> {
    if scene.items.len() > core.media_limits.max_files {
        let limit = core.media_limits.max_files.to_string();
        return vec![Effect::Error(trf(
            "Too many files at once (max {limit}). Add larger batches in the desktop app.",
            &[("limit", &limit)],
        ))];
    }
    if sync::read_only(core) {
        return vec![Effect::Error(tr("You have view access to this board.").into_owned())];
    }
    if core.board.is_none() {
        return vec![Effect::Error(tr("Open a board before adding media.").into_owned())];
    }

    let mut effects = Vec::new();
    let cx = scene.bounds[0] + scene.bounds[2] / 2.0;
    let cy = scene.bounds[1] + scene.bounds[3] / 2.0;
    let offset = [target[0] - cx, target[1] - cy];

    // Recreate PureRef groups (names and nesting) if the payload carried them.
    let mut group_map: std::collections::HashMap<u32, String> = std::collections::HashMap::new();
    let mut pending_groups: BTreeMap<String, ref_editor::Group> = BTreeMap::new();
    if !scene.groups.is_empty() && let Some(board) = core.board.as_mut() {
        for g in &scene.groups {
            group_map.insert(g.id, board.new_id());
        }
        let mut put_groups: BTreeMap<String, ref_editor::Group> = BTreeMap::new();
        for g in &scene.groups {
            if let Some(new_id) = group_map.get(&g.id) {
                put_groups.insert(
                    new_id.clone(),
                    ref_editor::Group {
                        name: g.name.clone(),
                        parent: g.parent_id.and_then(|pid| group_map.get(&pid).cloned()),
                        fill: None,
                        ..Default::default()
                    },
                );
            }
        }
        pending_groups = put_groups;
    }

    // Preserve exact PureRef stacking order above all existing items on the board.
    let mut z_order: Vec<usize> = (0..scene.items.len()).collect();
    z_order.sort_by(|&a, &b| scene.items[a].z.total_cmp(&scene.items[b].z).then(a.cmp(&b)));
    let mut z_rank = vec![0usize; scene.items.len()];
    for (rank, &idx) in z_order.iter().enumerate() {
        z_rank[idx] = rank;
    }
    let z_start = *base_z + 1.0;
    *base_z += scene.items.len() as f64;

    let all_bounds: Vec<[f64; 4]> = scene.items.iter().map(|i| i.world_bounds).collect();
    let mut failed: Vec<ExactPlacement> = Vec::new();
    // Exact download of the URL PureRef stored (no Pinterest/ArtStation upgrade), once per distinct
    // URL and recorded size. Local paths and non-public URLs take the fallback.
    let mut queue: std::collections::VecDeque<(String, Vec<ExactPlacement>)> = Default::default();
    for (idx, item) in scene.items.into_iter().enumerate() {
        let (rotation, flip_x, flip_y) = upright_flips(item.rotation, item.scale_x < 0.0, item.scale_y < 0.0);
        let exact = ExactPlacement {
            index: idx,
            x: item.x + offset[0],
            y: item.y + offset[1],
            width: item.width,
            height: item.height,
            rotation,
            flip_x,
            flip_y,
            crop: item.crop.map(|c| c.map(f64::from)),
            crop_mask: item.crop_mask,
            opacity: item.opacity.clamp(0.0, 1.0),
            z: z_start + z_rank[idx] as f64,
            name: item.name,
            group: item.group_id.and_then(|gid| group_map.get(&gid).cloned()),
            world_bounds: item.world_bounds,
            expected: (item.source_width > 0 && item.source_height > 0)
                .then_some((item.source_width, item.source_height)),
            exact: item.exact,
        };
        let url = if item.exact && ref_pur::is_http_url(&item.source) {
            validate_public_http_url(&item.source).ok()
        } else {
            None
        };
        let Some(url) = url else {
            failed.push(exact);
            continue;
        };
        match queue.iter_mut().find(|(u, list)| *u == url && list[0].expected == exact.expected) {
            Some((_, list)) => list.push(exact),
            None => queue.push_back((url, vec![exact])),
        }
    }

    if core.media.pureref_batches.is_empty() {
        core.media.pureref_bytes_left = PUREREF_BATCH_BYTES;
    }
    core.media.next_batch = core.media.next_batch.wrapping_add(1).max(1);
    let batch_id = core.media.next_batch;
    core.media.pureref_batches.insert(
        batch_id,
        PureRefBatch {
            target,
            offset,
            scene_bounds: scene.bounds,
            all_bounds,
            composite,
            placed_ids: Vec::new(),
            failed,
            unrecoverable: scene.skipped_images,
            unknown_regions: scene.unknown_regions,
            queue,
            in_flight: 0,
            groups: pending_groups,
        },
    );
    effects.extend(pump_pureref_batches(core));
    effects
}

/// Start queued downloads of every active PureRef batch up to the shared concurrency cap, reserving
/// each download's bytes from the shared budget first (items fail once it is spent), and finalize
/// each batch with nothing queued or running.
fn pump_pureref_batches(core: &mut Core) -> Vec<Effect> {
    let mut effects = Vec::new();
    let mut started = false;
    let ids: Vec<u64> = core.media.pureref_batches.keys().copied().collect();
    for batch_id in ids {
        loop {
            let running: usize = core.media.pureref_batches.values().map(|b| b.in_flight).sum();
            if running >= PUREREF_MAX_CONCURRENT_FETCHES {
                break;
            }
            let reserved = core.media.pureref_bytes_left.min(PUREREF_FETCH_MAX_BYTES);
            let Some(batch) = core.media.pureref_batches.get_mut(&batch_id) else { break };
            let Some((url, exacts)) = batch.queue.pop_front() else { break };
            if reserved == 0 {
                batch.failed.extend(exacts);
                continue;
            }
            batch.in_flight += 1;
            core.media.pureref_bytes_left -= reserved;
            core.media.next_fetch = core.media.next_fetch.wrapping_add(1).max(1);
            let purpose = match exacts[0].expected {
                Some((w, h)) => format!("{PUREREF_FETCH_PREFIX}{}:{w}x{h}", core.media.next_fetch),
                None => format!("{PUREREF_FETCH_PREFIX}{}", core.media.next_fetch),
            };
            core.media.pending_fetches.insert(
                purpose.clone(),
                PendingFetch {
                    url: url.clone(),
                    kind: Kind::Image,
                    target: None,
                    fallbacks: Vec::new(),
                    batch: None,
                    og_tried: true,
                    public_only: true,
                    local_fallback: None,
                    board: core.board_id.clone(),
                    exacts,
                    pureref_batch: Some(batch_id),
                    reserved,
                },
            );
            started = true;
            effects.push(Effect::Fetch { url, purpose });
        }
        let idle = core.media.pureref_batches.get(&batch_id).is_some_and(|b| b.in_flight == 0 && b.queue.is_empty());
        if idle {
            effects.extend(finalize_pureref_batch(core, batch_id));
        }
    }
    if started {
        core.media.busy = Some(tr("Fetching media…").into_owned());
        effects.push(Effect::View);
    }
    effects
}

/// One PureRef download finished: place its items with `asset` (one node each) or record them for
/// the fallback, return the unused part of its reservation (`used` bytes stay charged; a failed
/// read keeps the whole reservation, since the shell may have read that much), and start the next
/// queued downloads.
fn finish_pureref_fetch(
    core: &mut Core,
    pending: PendingFetch,
    asset: Option<library::Asset>,
    used: Option<u64>,
) -> Vec<Effect> {
    let Some(batch_id) = pending.pureref_batch else { return Vec::new() };
    let mut effects = Vec::new();
    let mut misfit = Vec::new();
    let mut placed = Vec::new();
    let mut no_groups = BTreeMap::new();
    let groups = core.media.pureref_batches.get_mut(&batch_id).map_or(&mut no_groups, |b| &mut b.groups);
    match (asset, core.board.as_mut()) {
        (Some(asset), Some(board)) => {
            let nodes: Vec<Node> = pending
                .exacts
                .iter()
                .map(|e| node_from_exact_placement(board.new_id(), asset.clone(), Some(pending.url.clone()), e))
                .collect();
            match commit_pureref_nodes(board, groups, nodes) {
                Ok(change) => {
                    core.library.dirty = true;
                    placed = change.changed.clone();
                    effects.push(Effect::Items { changed: change.changed, deleted: change.deleted });
                }
                Err(_) => misfit = pending.exacts,
            }
        }
        _ => misfit = pending.exacts,
    }
    let refund = used.map_or(0, |n| pending.reserved.saturating_sub(n));
    core.media.pureref_bytes_left = core.media.pureref_bytes_left.saturating_add(refund).min(PUREREF_BATCH_BYTES);
    if let Some(batch) = core.media.pureref_batches.get_mut(&batch_id) {
        batch.in_flight = batch.in_flight.saturating_sub(1);
        if !placed.is_empty() {
            batch.placed_ids.extend(placed);
            core.selection = batch.placed_ids.clone();
            effects.push(Effect::Selection);
        }
        batch.failed.extend(misfit);
    }
    effects.extend(pump_pureref_batches(core));
    if core.media.pending_fetches.is_empty() && is_fetching_busy(core) {
        effects.extend(clear_busy(core));
    }
    effects
}

/// Commit pasted PureRef nodes as one undo step, together with the not-yet-committed groups they
/// (or their ancestor groups) use, which then leave `pending`.
fn commit_pureref_nodes(
    board: &mut crate::doc::Board,
    pending: &mut BTreeMap<String, ref_editor::Group>,
    items: Vec<Node>,
) -> Result<crate::doc::Change> {
    let mut groups = BTreeMap::new();
    for node in &items {
        let mut next = node.group.clone();
        while let Some(id) = next {
            if groups.contains_key(&id) {
                break;
            }
            let Some(group) = pending.get(&id) else { break };
            next = group.parent.clone();
            groups.insert(id, group.clone());
        }
    }
    let change = if groups.is_empty() {
        board.commit(Command::Put { items })?
    } else {
        board.commit(Command::PutBundle { groups: groups.clone(), items })?
    };
    pending.retain(|id, _| !groups.contains_key(id));
    Ok(change)
}

/// Store the clipboard composite with its original bytes (a TIFF stays a TIFF).
fn store_composite(core: &mut Core, comp: &crate::drop::DropFile) -> Option<library::Asset> {
    let (mime, width, height) = library::validate_media_bytes(core, &comp.bytes).ok()?;
    let hash = blake3::hash(&comp.bytes).to_hex().to_string();
    library::store_blob_precomputed(core, &comp.name, &comp.bytes, hash, mime, width, height, true).ok()
}

/// Whether a failed item can be cut from the composite without capturing another item: it is
/// upright, exactly representable (no skew or projection), and its world box overlaps no other
/// copied item.
fn isolated_region(exact: &ExactPlacement, all_bounds: &[[f64; 4]]) -> bool {
    upright(exact)
        && all_bounds
            .iter()
            .enumerate()
            .all(|(i, b)| i == exact.index || !crate::purclip::boxes_touch(&exact.world_bounds, b))
}

/// An exact item at 0°: its world box is its picture, and its crop and lasso map onto it directly.
fn upright(exact: &ExactPlacement) -> bool {
    let r = exact.rotation.rem_euclid(360.0);
    exact.exact && (r < 0.01 || r > 359.99)
}

/// A failed, isolated item rebuilt as its own image from the decoded composite: its region,
/// resampled to the size PureRef recorded for its source when the composite holds that resolution,
/// as lossless PNG bytes within the board's pixel and file limits, and whether its opacity was
/// taken out of the pixels. Only for items whose original bytes are not on the clipboard;
/// originals are always stored unchanged.
fn split_png(
    core: &Core,
    scene_bounds: &[f64; 4],
    exact: &ExactPlacement,
    comp: &image::RgbaImage,
    premultiplied: bool,
) -> Option<(Vec<u8>, bool)> {
    let rect = ref_pur::composite_crop_rect(*scene_bounds, exact.world_bounds, comp.width(), comp.height())?;
    // The composite shows only the cropped part: that part of the source is the target.
    let target = exact.expected.map(|(sw, sh)| match exact.crop {
        Some([_, _, cw, ch]) => (
            ((cw * f64::from(sw)).round() as u32).max(1),
            ((ch * f64::from(sh)).round() as u32).max(1),
        ),
        None => (sw, sh),
    });
    let split = crate::purclip::split_item(comp, premultiplied, rect, target, exact.flip_x, exact.flip_y, exact.opacity);
    let (w, h) = split.image.dimensions();
    library::validate_image_pixels_for(core, f64::from(w), f64::from(h)).ok()?;
    let png = crate::purclip::png(&split.image)?;
    library::validate_media_size_with_limit(png.len() as u64, core.media_limits.max_file_bytes).ok()?;
    Some((png, split.opacity_restored))
}

/// Store a [`split_png`] and place it at the item's PureRef bounds with its flips, z, opacity,
/// name, group and lasso.
fn split_node(core: &mut Core, offset: [f64; 2], exact: &ExactPlacement, png: &[u8], opacity_restored: bool) -> Option<Node> {
    let label = if exact.name.trim().is_empty() { "image.png" } else { exact.name.trim() };
    let asset = library::store_blob(core, label, png).ok()?;
    let [wx0, wy0, wx1, wy1] = exact.world_bounds;
    let id = core.board.as_mut()?.new_id();
    let mut node = library::item(&id, Kind::Image, wx0 + offset[0], wy0 + offset[1]);
    node.width = (wx1 - wx0).max(1.0);
    node.height = (wy1 - wy0).max(1.0);
    node.z = exact.z;
    node.opacity = if opacity_restored { exact.opacity.clamp(0.0, 1.0) } else { 1.0 };
    node.name = exact.name.clone();
    node.group = exact.group.clone();
    node.asset = Some(asset.id);
    node.flip_x = exact.flip_x;
    node.flip_y = exact.flip_y;
    // The pixels are the crop rectangle, unflipped like a source: the lasso (normalized in that
    // rectangle, in source orientation) applies as it is. On an opaque composite the area outside
    // the lasso shows the background, so it must stay.
    if let Some(mask) = &exact.crop_mask {
        node.crop_shape = ref_editor::CropShape::Lasso;
        node.crop_mask = Some(mask.clone());
    }
    Some(node)
}

/// A node showing the world box `bounds` of the composite asset through a node crop, clipped to
/// `mask` (normalized in `bounds`, display orientation) when given.
#[allow(clippy::too_many_arguments)]
fn composite_crop_node(
    core: &mut Core,
    scene_bounds: &[f64; 4],
    offset: [f64; 2],
    bounds: [f64; 4],
    asset: &library::Asset,
    z: f64,
    name: String,
    group: Option<String>,
    mask: Option<Vec<[f64; 2]>>,
) -> Option<Node> {
    let (cw, ch) = (asset.width.round() as u32, asset.height.round() as u32);
    let [rx, ry, rw, rh] = ref_pur::composite_crop_rect(*scene_bounds, bounds, cw, ch)?;
    let [wx0, wy0, wx1, wy1] = bounds;
    let id = core.board.as_mut()?.new_id();
    let mut node = library::item(&id, Kind::Image, wx0 + offset[0], wy0 + offset[1]);
    node.width = (wx1 - wx0).max(1.0);
    node.height = (wy1 - wy0).max(1.0);
    node.z = z;
    // The composite already shows the items at their PureRef opacity: apply it once.
    node.opacity = 1.0;
    node.name = name;
    node.group = group;
    node.asset = Some(asset.id.clone());
    let (fw, fh) = (f64::from(cw), f64::from(ch));
    node.crop = Some([f64::from(rx) / fw, f64::from(ry) / fh, f64::from(rw) / fw, f64::from(rh) / fh]);
    if let Some(mask) = mask {
        node.crop_shape = ref_editor::CropShape::Lasso;
        node.crop_mask = Some(mask);
    }
    Some(node)
}

/// The lasso of an upright item in its composite region: the mask is in source orientation, the
/// composite shows the item flipped.
fn display_mask(exact: &ExactPlacement) -> Option<Vec<[f64; 2]>> {
    let mask = exact.crop_mask.as_ref().filter(|_| upright(exact))?;
    Some(
        mask.iter()
            .map(|&[x, y]| [if exact.flip_x { 1.0 - x } else { x }, if exact.flip_y { 1.0 - y } else { y }])
            .collect(),
    )
}

/// Composite regions for the items that stay in the composite: each group of touching ones becomes
/// one region (`overlap_clusters`). A region may be concave in what it covers but its box is
/// a rectangle, so an item cut out on its own whose box touches a region would show twice: it
/// moves from `split` back into the region, until no cut-out item touches any region. Returns the
/// regions as member indices into `unsplit` and their union box.
fn settle_regions<'a, T>(
    unsplit: &mut Vec<&'a ExactPlacement>,
    split: &mut Vec<(&'a ExactPlacement, T)>,
) -> Vec<(Vec<usize>, [f64; 4])> {
    loop {
        let boxes: Vec<[f64; 4]> = unsplit.iter().map(|e| e.world_bounds).collect();
        let clusters = crate::purclip::overlap_clusters(&boxes);
        let before = split.len();
        let mut kept = Vec::with_capacity(before);
        for (e, t) in split.drain(..) {
            if clusters.iter().any(|(_, b)| crate::purclip::boxes_touch(b, &e.world_bounds)) {
                unsplit.push(e);
            } else {
                kept.push((e, t));
            }
        }
        *split = kept;
        if split.len() == before {
            return clusters;
        }
    }
}

fn pureref_failure_message(count: usize) -> String {
    if count == 1 {
        tr("Could not fetch 1 image from PureRef.").into_owned()
    } else {
        trf("Could not fetch {count} images from PureRef.", &[("count", &count.to_string())])
    }
}

fn finalize_pureref_batch(core: &mut Core, batch_id: u64) -> Vec<Effect> {
    let Some(batch) = core.media.pureref_batches.remove(&batch_id) else {
        return Vec::new();
    };
    if core.board.is_none() || sync::read_only(core) {
        return Vec::new();
    }

    let nothing_fetched = batch.placed_ids.is_empty();
    let mut skipped = batch.unrecoverable;
    let mut effects = Vec::new();
    let mut all_ids = batch.placed_ids;
    // Each failed item that is isolated in the composite becomes its own image cut from it (see
    // `purclip`: only items whose original bytes are not on the clipboard ever get here). Isolation
    // is only known when every composite region has decoded bounds.
    let (recoverable, mut unsplit): (Vec<&ExactPlacement>, Vec<&ExactPlacement>) = if batch.unknown_regions == 0 {
        batch.failed.iter().partition(|e| isolated_region(e, &batch.all_bounds))
    } else {
        (Vec::new(), batch.failed.iter().collect())
    };
    let decoded = match (&batch.composite, recoverable.is_empty()) {
        (Some(comp), false) => ref_import::decode_rgba(&comp.bytes).ok(),
        _ => None,
    };
    let mut pngs: Vec<(&ExactPlacement, (Vec<u8>, bool))> = Vec::new();
    match &decoded {
        Some((img, premultiplied)) => {
            for exact in recoverable {
                match split_png(core, &batch.scene_bounds, exact, img, *premultiplied) {
                    Some(png) => pngs.push((exact, png)),
                    None => unsplit.push(exact),
                }
            }
        }
        None => unsplit.extend(recoverable),
    }
    drop(decoded);

    // Nothing came from a URL: the items that are not cut out stay visible as regions of the
    // composite (original bytes, node crop), one per group of touching ones; no item is ever
    // dropped. With URL items placed a region could show them twice, so the rest are counted in
    // one summary toast instead.
    let regions = nothing_fetched && batch.unknown_regions == 0 && batch.composite.is_some();
    let mut clusters = if regions { settle_regions(&mut unsplit, &mut pngs) } else { Vec::new() };
    let mut split: Vec<(&ExactPlacement, Node)> = Vec::new();
    let mut late_failure = false;
    for (exact, (png, opacity_restored)) in pngs {
        match split_node(core, batch.offset, exact, &png, opacity_restored) {
            Some(node) => split.push((exact, node)),
            None => {
                unsplit.push(exact);
                late_failure = true;
            }
        }
    }
    if regions && late_failure {
        // A store that failed late puts its item back in a region: settle again (a node pulled
        // back leaves only an unreferenced blob, which board cleanup frees).
        clusters = settle_regions(&mut unsplit, &mut split);
    }
    let mut nodes: Vec<Node> = split.into_iter().map(|(_, node)| node).collect();

    // Nothing placed and nothing split: paste the whole composite (original bytes) as one image.
    if nothing_fetched && nodes.is_empty() {
        if let Some(comp) = &batch.composite
            && let Some(asset) = store_composite(core, comp)
        {
            let board = core.board.as_mut().unwrap();
            let mut node = library::item(&board.new_id(), Kind::Image, 0.0, 0.0);
            node.width = asset.width;
            node.height = asset.height;
            node.name = comp.name.clone();
            node.asset = Some(asset.id);
            node.z = board.items().iter().map(|n| n.z).fold(0.0f64, f64::max) + 1.0;
            return place_fetched_node(core, node, Some(batch.target), None);
        }
        let n = (batch.failed.len() + batch.unrecoverable).max(1);
        return vec![Effect::Error(pureref_failure_message(n)), Effect::View];
    }

    if regions {
        let comp_asset = batch.composite.as_ref().and_then(|comp| store_composite(core, comp));
        for (members, bounds) in clusters {
            let node = comp_asset.as_ref().and_then(|asset| {
                let z = members.iter().map(|&m| unsplit[m].z).fold(f64::MIN, f64::max);
                let group = unsplit[members[0]].group.clone();
                let group = members.iter().all(|&m| unsplit[m].group == group).then_some(group).flatten();
                let (name, mask) = match members[..] {
                    [only] => (unsplit[only].name.clone(), display_mask(unsplit[only])),
                    _ => (asset.name.clone(), None),
                };
                composite_crop_node(core, &batch.scene_bounds, batch.offset, bounds, asset, z, name, group, mask)
            });
            match node {
                Some(node) => nodes.push(node),
                None => skipped += members.len(),
            }
        }
    } else {
        skipped += unsplit.len();
    }

    let mut groups = batch.groups;
    if !nodes.is_empty() && let Some(board) = core.board.as_mut() {
        match commit_pureref_nodes(board, &mut groups, nodes) {
            Ok(change) => {
                core.library.dirty = true;
                all_ids.extend(change.changed.iter().cloned());
                effects.push(Effect::Items { changed: change.changed, deleted: change.deleted });
            }
            Err(err) => effects.push(Effect::Error(err.to_string())),
        }
    }
    core.selection = all_ids;
    effects.push(Effect::Selection);
    if skipped > 0 {
        effects.push(Effect::Error(pureref_failure_message(skipped)));
    }
    effects.push(Effect::View);
    effects
}

fn looks_like_html(bytes: &[u8]) -> bool {
    let sample = &bytes[..bytes.len().min(4096)];
    let lower = String::from_utf8_lossy(sample).to_ascii_lowercase();
    lower.contains("<meta")
        || lower.contains("<!doctype html")
        || lower.contains("<html")
        || lower.contains("<head")
        || lower.contains("<link")
}

/// Store fetched bytes as a board asset and place them, honouring the open board's media limits.
#[allow(clippy::too_many_arguments)]
fn place_fetched_media(
    core: &mut Core,
    url: &str,
    name: &str,
    bytes: Vec<u8>,
    mime: &str,
    hint: Kind,
    target: Option<[f64; 2]>,
    batch: Option<u64>,
    max_bytes: u64,
) -> Result<Vec<Effect>> {
    ensure!(!sync::read_only(core), "{}", tr("You have view access to this board."));
    ensure!(core.board.is_some(), "{}", tr("Open a board before adding media."));
    library::validate_media_size_with_limit(bytes.len() as u64, max_bytes).map_err(anyhow::Error::msg)?;
    ensure!(library::is_supported_media_mime(mime), "{}", download_error(url, None));
    let label = if !name.trim().is_empty() { name.trim().to_owned() } else { url_filename(url) };
    let optimized = library::AutoOptimize::from_core(core).and_then(|opts| library::optimize_import(&label, &bytes, &opts));
    let (label, bytes) = match optimized {
        Some(done) => done,
        None => (label, bytes),
    };
    let asset = library::store_blob(core, &label, &bytes)?;
    Ok(place_asset_media(core, url, &label, asset, hint, target, batch))
}

/// Store a fetched reply whose media the shell already sniffed, hashed, stored and dhashed, honouring
/// the open board's media limits, then place it like any other fetch.
fn place_fetched_primed(
    core: &mut Core,
    url: &str,
    name: &str,
    hash: &str,
    hint: Kind,
    target: Option<[f64; 2]>,
    batch: Option<u64>,
) -> Result<Vec<Effect>> {
    ensure!(!sync::read_only(core), "{}", tr("You have view access to this board."));
    ensure!(core.board.is_some(), "{}", tr("Open a board before adding media."));
    let label = if !name.trim().is_empty() { name.trim().to_owned() } else { url_filename(url) };
    let asset = library::store_primed_blob(core, &label, hash, true).map_err(anyhow::Error::msg)?;
    Ok(place_asset_media(core, url, &label, asset, hint, target, batch))
}

/// Whether a fetch's local fallback is media the board can place.
fn local_fallback_supported(core: &Core, fallback: &crate::drop::FetchFallback) -> bool {
    match fallback {
        crate::drop::FetchFallback::Bytes(file) => {
            library::probe_media(&file.bytes).is_some_and(|(mime, _, _)| library::is_supported_media_mime(&mime))
        }
        crate::drop::FetchFallback::Prepared(file) => {
            core.library.primed.get(&file.hash).is_some_and(|meta| library::is_supported_media_mime(&meta.mime))
        }
    }
}

/// Place the bitmap or thumbnail a drop arrived with once every URL for its original failed, and say
/// that the original could not be fetched.
fn place_local_fallback(
    core: &mut Core,
    pending: &PendingFetch,
    fallback: crate::drop::FetchFallback,
    max_bytes: u64,
) -> Result<Vec<Effect>> {
    ensure!(local_fallback_supported(core, &fallback), "{}", download_error(&pending.url, None));
    let mut fx = match fallback {
        crate::drop::FetchFallback::Bytes(file) => {
            let mime = library::probe_media(&file.bytes).map(|(mime, _, _)| mime).unwrap_or_default();
            place_fetched_media(
                core,
                &pending.url,
                &file.name,
                file.bytes,
                &mime,
                pending.kind,
                pending.target,
                pending.batch,
                max_bytes,
            )?
        }
        crate::drop::FetchFallback::Prepared(file) => {
            place_fetched_primed(core, &pending.url, &file.name, &file.hash, pending.kind, pending.target, pending.batch)?
        }
    };
    fx.push(Effect::Notice(tr("The original could not be downloaded; added the copy that came with it.").into_owned()));
    Ok(fx)
}

/// Turn a stored board asset into a placed fetched item (kind, duplicate check, node, placement).
fn place_asset_media(
    core: &mut Core,
    url: &str,
    label: &str,
    asset: library::Asset,
    _hint: Kind,
    target: Option<[f64; 2]>,
    batch: Option<u64>,
) -> Vec<Effect> {
    // The stored bytes decide: a `.gif` URL that serves a still PNG is an image.
    let kind = asset.kind();
    let existing_dup = crate::dedup::find_existing_match(
        core,
        &asset.id,
        asset.dhash,
        matches!(kind, Kind::Image | Kind::Gif),
    );
    let nearest = default_nearest_sampling(core);
    let board = core.board.as_mut().unwrap();
    let mut node = library::item(&board.new_id(), kind, 0.0, 0.0);
    node.width = asset.width;
    node.height = asset.height;
    node.name = label.to_owned();
    node.asset = Some(asset.id);
    node.url = Some(url.to_owned());
    node.nearest = nearest;
    node.z = board.items().iter().map(|n| n.z).fold(0.0f64, f64::max) + 1.0;
    let mut fx = place_fetched_node(core, node, target, batch);
    crate::dedup::warn_if_duplicate(core, existing_dup, &mut fx);
    fx
}

/// Complete a shell `Effect::Fetch` reply arriving as `Event::File`, enforcing `core.media_limits`.
pub fn finish_fetch(core: &mut Core, purpose: &str, name: &str, bytes: Vec<u8>) -> Vec<Effect> {
    finish_fetch_with_limit(core, purpose, name, bytes, core.media_limits.max_file_bytes)
}

/// Complete a shell `Effect::Fetch` reply with an explicit byte-size limit.
pub(crate) fn finish_fetch_with_limit(
    core: &mut Core,
    purpose: &str,
    name: &str,
    bytes: Vec<u8>,
    max_bytes: u64,
) -> Vec<Effect> {
    let Some(mut pending) = core.media.pending_fetches.remove(purpose) else { return Vec::new() };
    // A reply for a board the user has left while the download ran is stale, not a failure: it must
    // not place anything, start the old board's fallbacks, or toast an error on the board open now.
    if pending.board != core.board_id {
        return discard_stale_fetch(core, purpose, pending.batch, pending.pureref_batch);
    }
    if pending.pureref_batch.is_some() {
        let size = bytes.len() as u64;
        // Validated before anything is stored, so a rejected download never enters the asset index.
        let asset = if !sync::read_only(core) && core.board.is_some() {
            let (mime, width, height) =
                library::probe_media(&bytes).unwrap_or_else(|| ("application/octet-stream".into(), 0., 0.));
            let ok = size <= max_bytes
                && pureref_media_fits(&pending.exacts, &mime, width, height, size, pending.reserved);
            let label = if !name.trim().is_empty() { name.trim().to_owned() } else { url_filename(&pending.url) };
            if ok { library::store_blob(core, &label, &bytes).ok() } else { None }
        } else {
            None
        };
        return finish_pureref_fetch(core, pending, asset, Some(size));
    }
    let name = name.to_owned();
    // A malformed image header is not media: never place it at an invented size.
    let (mime, _, _) = library::probe_media(&bytes).unwrap_or_else(|| ("application/octet-stream".into(), 0., 0.));
    let is_media = library::is_supported_media_mime(&mime);
    if !is_media && !sync::read_only(core) && core.board.is_some() {
        // Only a public-only fetch may be scraped: its HTML can never come from a private host.
        if !pending.og_tried && pending.public_only && looks_like_html(&bytes) {
            let head = &bytes[..bytes.len().min(2 * 1024 * 1024)];
            let html = String::from_utf8_lossy(head);
            let page_urls = crate::drop::extract_page_images(&html, &pending.url);
            if page_urls.len() > 1 {
                let batch = pending.batch;
                let done = core.media.pending_fetches.is_empty() && is_fetching_busy(core);
                if done { core.media.busy = None; }
                let from_picker = core.sync.import_media.fetching.as_deref() == Some(purpose);
                if from_picker {
                    core.sync.import_media.fetching = None;
                }
                prune_finished_batch(core, batch);
                let mut fx = crate::panels::import_media::open_page_images(
                    core,
                    &pending.url,
                    page_urls,
                    pending.target,
                    !from_picker,
                );
                if done {
                    fx.extend(resume_update(core));
                }
                return fx;
            }
            if !page_urls.is_empty() {
                let mut next = Vec::new();
                for og in page_urls {
                    for candidate in crate::drop::expand_high_res_urls(&og) {
                        if candidate != pending.url && !next.contains(&candidate) {
                            next.push(candidate);
                        }
                    }
                }
                for existing in pending.fallbacks {
                    if existing != pending.url && !next.contains(&existing) {
                        next.push(existing);
                    }
                }
                pending.fallbacks = next;
                pending.og_tried = true;
                pending.public_only = true;
            }
        }
        if !pending.fallbacks.is_empty()
            && let Some(fallback_fx) = try_fallback_fetch(core, pending.clone())
        {
            if core.media.pending_fetches.is_empty() && is_fetching_busy(core) {
                let mut fx = fallback_fx;
                fx.extend(clear_busy(core));
                return fx;
            }
            return fallback_fx;
        }
    }
    // Every URL was exhausted: place the representation the drop arrived with.
    if !is_media
        && pending.fallbacks.is_empty()
        && let Some(fallback) = pending.local_fallback.take()
    {
        let batch = pending.batch;
        let done = core.media.pending_fetches.is_empty() && is_fetching_busy(core);
        if done { core.media.busy = None; }
        let from_picker = core.sync.import_media.fetching.as_deref() == Some(purpose);
        if from_picker {
            core.sync.import_media.fetching = None;
        }
        let result = place_local_fallback(core, &pending, fallback, max_bytes);
        return finish_fetch_tail(core, from_picker, done, batch, result);
    }
    let batch = pending.batch;
    let done = core.media.pending_fetches.is_empty() && is_fetching_busy(core);
    if done { core.media.busy = None; }
    let from_picker = core.sync.import_media.fetching.as_deref() == Some(purpose);
    if from_picker {
        core.sync.import_media.fetching = None;
    }
    let result = place_fetched_media(
        core,
        &pending.url,
        &name,
        bytes,
        &mime,
        pending.kind,
        pending.target,
        batch,
        max_bytes,
    );
    finish_fetch_tail(core, from_picker, done, batch, result)
}

/// Shared end of a completed fetch: prune the batch, report the import picker outcome, and run a
/// queued update once the new media is on the board.
fn finish_fetch_tail(
    core: &mut Core,
    from_picker: bool,
    done: bool,
    batch: Option<u64>,
    result: Result<Vec<Effect>>,
) -> Vec<Effect> {
    prune_finished_batch(core, batch);
    let mut effects = match result {
        Ok(fx) => {
            if from_picker {
                core.sync.import_media.url.clear();
                core.sync.import_media.error.clear();
                core.sync.import_media.view = crate::panels::import_media::View::Choose;
                if core.dialog == Some(crate::ui::Panel::ImportMedia) {
                    core.dialog = None;
                }
            }
            fx
        }
        Err(e) => {
            let msg = e.to_string();
            if from_picker && core.dialog == Some(crate::ui::Panel::ImportMedia) {
                core.sync.import_media.error = msg.clone();
            }
            vec![Effect::Error(msg), Effect::View]
        }
    };
    // The new media is on the board first, so a queued update saves it too.
    if done { effects.extend(resume_update(core)); }
    effects
}

/// Complete a shell [`Effect::Fetch`] reply whose media the shell already sniffed, stored and dhashed
/// (`Event::FilePrepared`), so the main thread does no second decode, hash or blob write.
pub fn finish_fetch_prepared(core: &mut Core, purpose: &str, name: &str, hash: &str) -> Vec<Effect> {
    let Some(pending) = core.media.pending_fetches.get(purpose) else { return Vec::new() };
    // The blob was stored on the board the fetch was requested on. When that board is no longer open
    // (a switch, a close, or a library switch while the download ran) the reply is stale: it is
    // dropped silently, exactly like a late `Event::File` for a closed board. Routing it into
    // `fail_fetch` would report a network failure on the board open now and could run the old board's
    // fallback URLs (or place its `local_fallback` thumbnail) there.
    if pending.board != core.board_id {
        let batch = pending.batch;
        let pureref_batch = pending.pureref_batch;
        return discard_stale_fetch(core, purpose, batch, pureref_batch);
    }
    let prepared_media = core
        .library
        .primed
        .get(hash)
        .is_some_and(|meta| library::is_supported_media_mime(&meta.mime));
    // The metadata never arrived for a fetch that still belongs to this board: fall back exactly like
    // a network failure would.
    if !prepared_media {
        return fail_fetch(core, purpose, "");
    }
    let Some(pending) = core.media.pending_fetches.remove(purpose) else { return Vec::new() };
    let batch = pending.batch;
    let done = core.media.pending_fetches.is_empty() && is_fetching_busy(core);
    if done { core.media.busy = None; }
    if pending.pureref_batch.is_some() {
        let label = if !name.trim().is_empty() { name.trim().to_owned() } else { url_filename(&pending.url) };
        let meta = core.library.primed.get(hash).cloned();
        let size = meta.as_ref().map(|m| m.size);
        // The shell only prepares an image of the recorded size; checked again before the asset is
        // registered, so a mismatch never enters the board's asset index.
        let fits = meta.as_ref().is_some_and(|m| {
            pureref_media_fits(&pending.exacts, &m.mime, m.width, m.height, m.size, pending.reserved)
        });
        let asset = if fits && !sync::read_only(core) && core.board.is_some() {
            library::store_primed_blob(core, &label, hash, true).ok()
        } else {
            None
        };
        return finish_pureref_fetch(core, pending, asset, size);
    }
    let from_picker = core.sync.import_media.fetching.as_deref() == Some(purpose);
    if from_picker {
        core.sync.import_media.fetching = None;
    }
    let result = place_fetched_primed(
        core,
        &pending.url,
        name,
        hash,
        pending.kind,
        pending.target,
        batch,
    );
    finish_fetch_tail(core, from_picker, done, batch, result)
}

/// Drop a reply whose fetch belonged to a board (or library folder) the user has since left: forget the
/// request, release the fetching state it held, prune its batch, and place or report nothing.
fn discard_stale_fetch(
    core: &mut Core,
    purpose: &str,
    batch: Option<u64>,
    pureref_batch: Option<u64>,
) -> Vec<Effect> {
    core.media.pending_fetches.remove(purpose);
    if core.sync.import_media.fetching.as_deref() == Some(purpose) {
        core.sync.import_media.fetching = None;
    }
    prune_finished_batch(core, batch);
    // `reset` drops PureRef batches on a board switch; a batch that somehow survived its board is
    // dropped here with its composite and queue, never finalized onto the board open now.
    if let Some(pid) = pureref_batch {
        core.media.pureref_batches.remove(&pid);
    }
    if core.media.pending_fetches.is_empty() && is_fetching_busy(core) {
        clear_busy(core)
    } else {
        Vec::new()
    }
}

/// Clear a failed shell download without disturbing other requests or a newly opened board.
pub fn fail_fetch(core: &mut Core, purpose: &str, message: &str) -> Vec<Effect> {
    let Some(pending) = core.media.pending_fetches.remove(purpose) else {
        return fail_shell_file(core, purpose, message);
    };
    if let Some(pureref_batch) = pending.pureref_batch {
        if pending.board != core.board_id {
            return discard_stale_fetch(core, purpose, pending.batch, Some(pureref_batch));
        }
        return finish_pureref_fetch(core, pending, None, None);
    }
    // A failure for a board the user has left must not try the old board's fallbacks or place its
    // bitmap on the board open now.
    if pending.board != core.board_id {
        return discard_stale_fetch(core, purpose, pending.batch, None);
    }
    let from_picker = core.sync.import_media.fetching.as_deref() == Some(purpose);
    if from_picker {
        core.sync.import_media.fetching = None;
    }
    if !pending.fallbacks.is_empty() && !sync::read_only(core) && core.board.is_some()
        && let Some(fallback_fx) = try_fallback_fetch(core, pending.clone())
    {
        if core.media.pending_fetches.is_empty() && is_fetching_busy(core) {
            let mut fx = fallback_fx;
            fx.extend(clear_busy(core));
            return fx;
        }
        return fallback_fx;
    }
    if pending.fallbacks.is_empty()
        && let Some(fallback) = pending.local_fallback.clone()
        && local_fallback_supported(core, &fallback)
    {
        let result = place_local_fallback(core, &pending, fallback, core.media_limits.max_file_bytes);
        // Pruned only after placing, so the fallback still takes its batch's shared scale.
        prune_finished_batch(core, pending.batch);
        let mut effects = match result {
            Ok(fx) => fx,
            Err(e) => vec![Effect::Error(e.to_string()), Effect::View],
        };
        if core.media.pending_fetches.is_empty() && is_fetching_busy(core) {
            effects.extend(clear_busy(core));
        }
        return effects;
    }
    prune_finished_batch(core, pending.batch);
    let err_msg = shell_file_message(message).unwrap_or_else(|| download_error(&pending.url, None));
    if from_picker && core.dialog == Some(crate::ui::Panel::ImportMedia) {
        core.sync.import_media.error = err_msg.clone();
    }
    let mut effects = vec![Effect::Error(err_msg), Effect::View];
    if core.media.pending_fetches.is_empty() && is_fetching_busy(core) {
        effects.extend(clear_busy(core));
    }
    effects
}

/// The text for a shell failure detail: the fixed codes `quota`, `too-large` and `network` become the core's
/// translated text (`network` and an empty detail give `None`, so the caller picks its own default); any other
/// text is already a message (the core's own `accepts` refusal, or a desktop detail) and is kept.
fn shell_file_message(message: &str) -> Option<String> {
    match message.trim() {
        "" | "network" => None,
        "quota" => Some(tr("Not enough browser storage left to keep this file.").into_owned()),
        "too-large" => Some(tr("This file is too large for the browser.").into_owned()),
        other => Some(other.to_owned()),
    }
}

/// A failure with no pending fetch: a dropped, pasted or picked file the shell could not read or store. The user
/// must see it. A stale `media-url:` reply (its board was closed or it was already answered) stays silent.
fn fail_shell_file(core: &mut Core, purpose: &str, message: &str) -> Vec<Effect> {
    if purpose.starts_with("media-url:") {
        return Vec::new();
    }
    let text = shell_file_message(message).unwrap_or_else(|| {
        if purpose == "paste" {
            match core.shortcut_display(crate::action::Action::Paste) {
                Some(keys) => trf("The browser can't read the clipboard here. Press {keys} to paste.", &[("keys", &keys)]),
                None => tr("The browser can't read the clipboard here. Use the paste key instead.").into_owned(),
            }
        } else {
            tr("Couldn't add this file.").into_owned()
        }
    });
    vec![Effect::Error(text), Effect::View]
}

/// Show restart feedback immediately. The shell owns saving and handing off the update.
pub fn apply_update(core: &mut Core) -> Vec<Effect> {
    let settings::UpdateStatus::Ready { version, notes } = core.settings.update_status() else {
        return Vec::new();
    };
    core.settings.set_update_status(settings::UpdateStatus::Restarting {
        version: version.clone(),
        notes: notes.clone(),
    });
    core.media.update_queued = true;
    let mut effects = resume_update(core);
    effects.push(Effect::View);
    effects
}

fn resume_update(core: &mut Core) -> Vec<Effect> {
    if core.media.busy.is_some() || !std::mem::take(&mut core.media.update_queued) {
        return Vec::new();
    }
    vec![Effect::ApplyUpdate]
}

/// Clears the busy pill and runs an update the person asked for while the work was running.
pub(crate) fn clear_busy(core: &mut Core) -> Vec<Effect> {
    core.media.busy = None;
    resume_update(core)
}

fn url_filename(url: &str) -> String {
    let trimmed = url.split(['?', '#']).next().unwrap_or(url).trim_end_matches('/');
    trimmed
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("media")
        .chars()
        .take(120)
        .collect()
}

/// Open the single selected item's validated `http://`/`https://` source URL via [`Effect::OpenUrl`].
pub fn open_source_url(core: &Core) -> Vec<Effect> {
    let [id] = core.selection.as_slice() else { return Vec::new() };
    let Some(url) = core.board.as_ref().and_then(|b| b.get(id)).and_then(|it| it.url.as_deref()) else {
        return Vec::new();
    };
    match validate_http_url(url) {
        Ok(valid) => vec![Effect::OpenUrl(valid)],
        Err(msg) => vec![Effect::Error(msg)],
    }
}

/// Return whether the single selected item has a valid `http://` or `https://` source URL.
pub fn has_source_url(core: &Core) -> bool {
    let [id] = core.selection.as_slice() else { return false };
    core.board
        .as_ref()
        .and_then(|b| b.get(id))
        .and_then(|it| it.url.as_deref())
        .is_some_and(|u| validate_http_url(u).is_ok())
}

/// Release decoded media memory (PureRef 2.1 Canvas ▸ Optimize): the shell drops its image textures and
/// decoded cache and reloads the visible assets on demand, so only what is on screen stays resident.
pub fn optimize_canvas(core: &Core) -> Vec<Effect> {
    if core.board.is_none() { return Vec::new(); }
    vec![Effect::ReleaseImageCache]
}

/// Pack every item with the smart fit layout, bring the packed block into view, then release media memory
/// (PureRef 2.1 Canvas ▸ Pack all and optimize).
///
/// The whole-board selection is temporary: the user's selection comes back before the effects run, and the
/// pack is one undo step.
pub fn pack_all_and_optimize(core: &mut Core) -> Vec<Effect> {
    let Some(ids) = core.board.as_ref().map(|board| board.items().into_iter().map(|node| node.id.clone()).collect::<Vec<_>>()) else {
        return Vec::new();
    };
    if ids.len() < 2 { return Vec::new(); }
    if crate::sync::read_only(core) {
        return vec![Effect::Error(tr("You have view access to this board.").into_owned()), Effect::View];
    }
    let previous = std::mem::replace(&mut core.selection, ids);
    let mut effects = crate::arrange::run(core, crate::arrange::Layout::Fit);
    core.selection = previous;
    if effects.iter().any(|effect| matches!(effect, Effect::Items { .. })) {
        // The packed block sits at the old content origin: bring it into view like PureRef does.
        effects.extend(crate::modes::fit(core, false));
    }
    effects.push(Effect::ReleaseImageCache);
    effects
}

/// PureRef 2.1 Images ▸ Manage images.
///
/// MiRef has no separate media dialog (that panel is out of this task's files), so this selects every media
/// item, opens the existing Layers hierarchy on desktop and reports the image count and stored size; a
/// missing blob adds the relink hint. A phone sheet keeps the selection and the report only.
pub fn manage_images(core: &mut Core) -> Vec<Effect> {
    let Some((media, hashes)) = core.board.as_ref().map(|board| {
        let media: Vec<String> = board
            .items()
            .into_iter()
            .filter(|node| matches!(node.kind, Kind::Image | Kind::Gif | Kind::Video | Kind::Embed))
            .map(|node| node.id.clone())
            .collect();
        let hashes: std::collections::BTreeSet<String> = board
            .items()
            .into_iter()
            .filter_map(|node| node.asset.clone().filter(|hash| library::valid_blob_hash(hash)))
            .collect();
        (media, hashes)
    }) else {
        return Vec::new();
    };
    if media.is_empty() {
        return vec![Effect::Notice(tr("Add images, GIFs, videos, or web links.").into_owned()), Effect::View];
    }
    let bytes: u64 = hashes.iter().filter_map(|hash| core.library.assets.get(hash)).map(|asset| asset.size).sum();
    let size = library::format_bytes(bytes);
    let count = media.len();
    let notice = if count == 1 {
        trf("Manage images: 1 image ({size}).", &[("size", &size)])
    } else {
        let count = count.to_string();
        trf("Manage images: {count} images ({size}).", &[("count", &count), ("size", &size)])
    };
    let mut effects = Vec::new();
    if !library::missing_media(core).is_empty() {
        effects.push(Effect::Notice(tr("Some media files are missing from this device.").into_owned()));
    }
    effects.push(Effect::Notice(notice));
    core.selection = media;
    effects.push(Effect::Selection);
    if !core.compact && core.dialog != Some(crate::ui::Panel::Layers) {
        core.dialog = Some(crate::ui::Panel::Layers);
    }
    effects.push(Effect::View);
    effects
}

/// Build the six Studio sample board items centered around `center` for dark or light themes.
pub fn sample_items(board: &mut crate::doc::Board, center: [f64; 2], dark: bool) -> Vec<Node> {
    let (px, py) = (center[0], center[1]);
    let mut heading = library::item(&board.new_id(), Kind::Text, px - 390.0, py - 270.0);
    heading.name = "Direction".into();
    heading.text = "Make room for an idea.".into();
    heading.font_size = 40.0;
    heading.width = 780.0;
    heading.height = 80.0;
    heading.fill = if dark { "#e0e1e2" } else { "#202936" }.into();
    heading.stroke = "transparent".into();
    heading.stroke_width = 0.0;
    heading.z = 1.0;

    let mut note = library::item(&board.new_id(), Kind::Note, px - 390.0, py - 150.0);
    note.name = "Note".into();
    note.text = "Collect a reference.\nDraw a connection.\nBuild something together.".into();
    note.width = 280.0;
    note.height = 220.0;
    note.font_size = 23.0;
    note.fill = "#fff0b3".into();
    note.stroke = "transparent".into();
    note.stroke_width = 0.0;
    note.z = 2.0;

    let mut rect = library::item(&board.new_id(), Kind::Rectangle, px - 60.0, py - 140.0);
    rect.name = "Rectangle".into();
    rect.width = 180.0;
    rect.height = 180.0;
    rect.fill = "#d5efe0".into();
    rect.stroke = "#6a9c82".into();
    rect.stroke_width = 2.0;
    rect.rotation = -8.0;
    rect.z = 3.0;

    let mut ellipse = library::item(&board.new_id(), Kind::Ellipse, px + 155.0, py - 120.0);
    ellipse.name = "Ellipse".into();
    ellipse.width = 180.0;
    ellipse.height = 180.0;
    ellipse.fill = "#f7dbe1".into();
    ellipse.stroke = "#b66d85".into();
    ellipse.stroke_width = 2.0;
    ellipse.z = 4.0;

    let mut path = library::item(&board.new_id(), Kind::Path, px - 30.0, py + 120.0);
    path.name = "Path".into();
    path.width = 330.0;
    path.height = 50.0;
    path.fill = "transparent".into();
    path.stroke = "#2458d3".into();
    path.stroke_width = 4.0;
    path.points = vec![[0.0, 25.0], [80.0, 0.0], [160.0, 45.0], [240.0, 5.0], [330.0, 25.0]];
    path.z = 5.0;

    let mut hint = library::item(&board.new_id(), Kind::Text, px - 390.0, py + 120.0);
    hint.name = "Text".into();
    hint.text = "Xin chào, ý tưởng mới.\nDouble-click any note to edit.".into();
    hint.font_size = 20.0;
    hint.width = 320.0;
    hint.height = 100.0;
    hint.fill = if dark { "#aab4c2" } else { "#596679" }.into();
    hint.stroke = "transparent".into();
    hint.stroke_width = 0.0;
    hint.z = 6.0;

    vec![heading, note, rect, ellipse, path, hint]
}

/// Insert the old Studio app's sample board items into the open board in one undo step and fit camera.
pub fn insert_sample_board(core: &mut Core) -> Vec<Effect> {
    cut!();
    if sync::read_only(core) {
        return vec![Effect::Error(tr("You have view access to this board.").into_owned())];
    }
    let dark = core.settings().get("theme") != Some(&settings::Value::Text("light".into()));
    let center = core.camera.to_world(core.viewport_center());
    let nodes = {
        let Some(board) = core.board.as_mut() else { return Vec::new() };
        sample_items(board, center, dark)
    };
    let mut effects = core.commit_board(Command::Put { items: nodes });
    if !core.selection.is_empty() {
        core.selection.clear();
        effects.push(Effect::Selection);
    }
    if core.viewport[2] > 0.0 && core.viewport[3] > 0.0 {
        if let Some(board) = core.board.as_ref() {
            let items = board.items();
            if let Some(ext) = camera::extent(&items) {
                core.camera = camera::Camera::fit_flipped(ext, core.viewport, core.camera.flip_x);
            }
        }
    }
    if !effects.contains(&Effect::View) {
        effects.push(Effect::View);
    }
    effects
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::Action;
    use crate::library::tests::setup;
    use crate::Event;

    #[test]
    fn playback_speed_cycle_and_labels() {
        let mut speed = 4.0;
        for (rate, label) in [(0.25, "0.25×"), (0.5, "0.5×"), (1.0, "1×"), (1.5, "1.5×"), (2.0, "2×"), (4.0, "4×")] {
            speed = next_speed(speed);
            assert_eq!(speed, rate);
            assert_eq!(format_speed(speed), label);
        }
    }

    #[test]
    fn split_png_honours_the_board_file_limit() {
        let (mut core, _, _) = setup();
        let noise = image::RgbaImage::from_fn(64, 64, |x, y| {
            let n = (x.wrapping_mul(2_654_435_761) ^ y.wrapping_mul(40_503)).wrapping_mul(2_246_822_519).to_le_bytes();
            image::Rgba([n[0], n[1], n[2], 255])
        });
        let exact = ExactPlacement {
            index: 0,
            x: 0.0,
            y: 0.0,
            width: 64.0,
            height: 64.0,
            rotation: 0.0,
            flip_x: false,
            flip_y: false,
            crop: None,
            crop_mask: None,
            opacity: 1.0,
            z: 1.0,
            name: "noise".into(),
            group: None,
            world_bounds: [0.0, 0.0, 64.0, 64.0],
            expected: Some((64, 64)),
            exact: true,
        };
        let bounds = [0.0, 0.0, 64.0, 64.0];
        let (png, _) = split_png(&core, &bounds, &exact, &noise, false).expect("fits the default limit");
        core.media_limits.max_file_bytes = png.len() as u64 - 1;
        assert!(split_png(&core, &bounds, &exact, &noise, false).is_none());
    }

    fn tiny_png(w: u32, h: u32, color: [u8; 4]) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(w, h, image::Rgba(color));
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    fn fetch_purpose(effects: &[Effect]) -> String {
        effects
            .iter()
            .find_map(|e| match e {
                Effect::Fetch { purpose, .. } => Some(purpose.clone()),
                _ => None,
            })
            .expect("expected Effect::Fetch")
    }

    /// Start a URL fetch and keep the request it filed, so a test can file it again after a board
    /// switch (the reply is then the only thing that can decline it).
    fn pending_url_fetch(
        core: &mut Core,
        url: &str,
        thumbnail: Option<Vec<u8>>,
    ) -> (String, PendingFetch) {
        let effects = request_url_with_fallback(
            core,
            url,
            Kind::Image,
            None,
            Vec::new(),
            None,
            thumbnail.map(|bytes| crate::drop::FetchFallback::Bytes(crate::drop::DropFile { name: "thumb.png".into(), bytes })),
        )
        .unwrap();
        let purpose = fetch_purpose(&effects);
        let pending = core.media.pending_fetches.get(&purpose).cloned().expect("the request is filed");
        (purpose, pending)
    }

    /// File a pending request again after a board switch, with its fetching state, as a shell that did
    /// not reset pending media work on the way out would leave it.
    fn requeue_pending(core: &mut Core, purpose: &str, pending: PendingFetch) {
        core.media.busy = Some(tr("Fetching media…").into_owned());
        core.media.pending_fetches.insert(purpose.to_owned(), pending);
    }

    #[test]
    fn a_prepared_fetch_places_the_stored_media_without_its_bytes() {
        let (mut core, store, _) = setup();
        library::create(&mut core, "Prepared fetch", "");
        let board = core.board_id().unwrap().to_owned();
        let purpose = fetch_purpose(&request_url(&mut core, "https://example.com/ship.png", Kind::Image).unwrap());
        let bytes = tiny_png(8, 5, [10, 20, 30, 255]);
        let hash = blake3::hash(&bytes).to_hex().to_string();
        store.files.borrow_mut().insert(library::blob_path(Some(&board), &hash).unwrap(), bytes.clone());
        core.prime_media(crate::library::PrimedMedia {
            hash: hash.clone(), mime: "image/png".into(), width: 8., height: 5., size: bytes.len() as u64, dhash: None, animated: false
        });
        let decodes = crate::dedup::dhash_decode_count();

        let st = core.ui_state(false, false);
        let effects = core.dispatch(
            Event::FilePrepared { purpose, name: "ship.png".into(), hash: hash.clone() },
            &st,
        );
        assert!(!effects.iter().any(|e| matches!(e, Effect::Error(_))), "{effects:?}");
        assert_eq!(crate::dedup::dhash_decode_count(), decodes, "no decode on the main thread");
        let item = core.board().unwrap().items()[0].clone();
        assert_eq!(item.url.as_deref(), Some("https://example.com/ship.png"));
        assert_eq!(item.asset.as_deref(), Some(hash.as_str()));
        assert_eq!((item.width, item.height), (8., 5.));
        assert!(core.media.pending_fetches.is_empty(), "the pending request completed");
    }

    #[test]
    fn a_prepared_fetch_whose_board_closed_lands_nowhere() {
        let (mut core, store, _) = setup();
        library::create(&mut core, "First", "");
        let board = core.board_id().unwrap().to_owned();
        // A dropped HTML card whose download may fail: its thumbnail is the local fallback that must
        // never be placed on a board the drop was not made on.
        let (purpose, pending) = pending_url_fetch(&mut core, "https://example.com/ship.png", Some(tiny_png(2, 2, [7, 8, 9, 255])));
        let bytes = tiny_png(4, 3, [90, 20, 30, 255]);
        let hash = blake3::hash(&bytes).to_hex().to_string();
        store.files.borrow_mut().insert(library::blob_path(Some(&board), &hash).unwrap(), bytes.clone());
        core.prime_media(crate::library::PrimedMedia {
            hash: hash.clone(), mime: "image/png".into(), width: 4., height: 3., size: bytes.len() as u64, dhash: None, animated: false
        });
        // The user opens another board before the download finishes: the blob belongs to the old one,
        // so the late reply is stale (exactly like a late `Event::File`).
        library::create(&mut core, "Second", "");
        assert!(core.media.pending_fetches.is_empty(), "opening a board discards pending media work");
        // File the request again, so what declines the reply is the reply itself and not the reset.
        requeue_pending(&mut core, &purpose, pending);
        let st = core.ui_state(false, false);
        let effects = core.dispatch(Event::FilePrepared { purpose: purpose.clone(), name: "ship.png".into(), hash }, &st);
        assert!(effects.is_empty(), "a stale reply is silent, not a download failure: {effects:?}");
        assert!(core.board().unwrap().items().is_empty(), "nothing lands on the new board");
        assert!(core.media.pending_fetches.is_empty(), "the stale request is forgotten");
        assert!(core.busy().is_none(), "its fetching state is released");
    }

    #[test]
    fn a_byte_reply_for_a_board_that_closed_lands_nowhere() {
        let (mut core, _, _) = setup();
        library::create(&mut core, "First", "");
        let (purpose, pending) = pending_url_fetch(&mut core, "https://example.com/ship.png", None);
        // The fetch was a plain sniff on the UI thread (an HTML page or an unsupported container), so
        // the board switch cannot be caught by the prepared path.
        library::create(&mut core, "Second", "");
        requeue_pending(&mut core, &purpose, pending);
        let placed = finish_fetch_with_limit(&mut core, &purpose, "ship.png", tiny_png(6, 5, [1, 2, 3, 255]), 1 << 20);
        assert!(placed.is_empty(), "{placed:?}");
        assert!(core.board().unwrap().items().is_empty(), "a stale download must not land on the new board");
        assert!(core.media.pending_fetches.is_empty());
        assert!(core.busy().is_none());
    }

    #[test]
    fn every_url_fetch_is_public_only_and_only_public_pages_are_scraped() {
        let (mut core, _, _) = setup();
        library::create(&mut core, "Public only", "");
        // Image-looking links, dropped/pasted links and typed links all refuse private hosts up front.
        for bad in ["http://127.0.0.1/a.png", "http://localhost/gallery", "http://10.0.0.2/a.jpg", "http://169.254.169.254/latest", "http://[fe80::1]/a.png"] {
            assert!(request_url(&mut core, bad, Kind::Image).is_err(), "{bad}");
            assert!(request_url_with_fallback(&mut core, bad, Kind::Image, None, Vec::new(), None, None).is_err(), "{bad}");
        }
        // A public one goes to the shell's public-only fetcher (re-checked at every redirect hop).
        let purpose = fetch_purpose(&request_url(&mut core, "https://example.com/shot.png", Kind::Image).unwrap());
        assert!(is_public_fetch(&purpose) && !purpose.starts_with(PUREREF_FETCH_PREFIX), "{purpose}");
        // A reply to a fetch that was not public-only is never scraped, so a redirect to a private page
        // can not be followed by an automatic request.
        let html = br#"<html><img src="https://attacker.example/exfil?a=1"></html>"#.to_vec();
        core.media.pending_fetches.get_mut(&purpose).unwrap().public_only = false;
        let fx = finish_fetch(&mut core, &purpose, "page", html);
        assert!(!fx.iter().any(|e| matches!(e, Effect::Fetch { .. })), "{fx:?}");
    }

    #[test]
    fn media_url_rejects_non_http_and_big() {
        let (mut core, _, _) = setup();
        library::create(&mut core, "Media test", "");

        for bad in [
            "",
            "ftp://example.com/a.png",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:image/png;base64,AAAA",
            "https://user:pass@example.com/a.png",
            "https://example.com/has space.png",
            "https://example.com:invalid/a.png",
            "https://[invalid]/a.png",
        ] {
            assert!(request_url(&mut core, bad, Kind::Image).is_err(), "should reject {bad:?}");
        }
        assert!(validate_media_size(library::MAX_MEDIA_FILE_BYTES).is_ok());
        assert!(validate_media_size(library::MAX_MEDIA_FILE_BYTES + 1).is_err());
        assert!(validate_http_url("https://[::1]:8080/a.png").is_ok());
        assert_eq!(
            provider_embed_url("https://youtu.be/abcdefghijk").unwrap(),
            Some("https://www.youtube-nocookie.com/embed/abcdefghijk".into()),
        );
        assert!(provider_embed_url("https://www.youtube.com/watch?v=bad").is_err());
        assert_eq!(provider_embed_url("https://example.com/ship.png").unwrap(), None);

        let effects = request_url(&mut core, "https://example.com/ship.png", Kind::Image).unwrap();
        let purpose = effects
            .iter()
            .find_map(|e| match e {
                Effect::Fetch { url, purpose } if url == "https://example.com/ship.png" => Some(purpose.clone()),
                _ => None,
            })
            .expect("expected Effect::Fetch");
        let big = tiny_png(8, 8, [10, 20, 30, 255]);
        let err = finish_fetch_with_limit(&mut core, &purpose, "ship.png", big.clone(), 16);
        assert!(err.iter().any(|e| matches!(e, Effect::Error(m) if m.contains("too large"))));
        assert!(core.board().unwrap().items().is_empty());

        let effects = request_url(&mut core, "https://example.com/ship.png", Kind::Image).unwrap();
        let purpose = effects
            .iter()
            .find_map(|e| match e {
                Effect::Fetch { purpose, .. } => Some(purpose.clone()),
                _ => None,
            })
            .unwrap();
        let ok = core.dispatch(
            Event::File { purpose, name: "ship.png".into(), bytes: big },
            &Default::default(),
        );
        assert!(ok.iter().any(|e| matches!(e, Effect::Items { changed, .. } if changed.len() == 1)));
        let item = core.board().unwrap().items()[0];
        assert_eq!(item.url.as_deref(), Some("https://example.com/ship.png"));
        assert!(item.asset.is_some());

        let effects = request_url(&mut core, "https://example.com/old.png", Kind::Image).unwrap();
        let purpose = effects.into_iter().find_map(|e| match e {
            Effect::Fetch { purpose, .. } => Some(purpose),
            _ => None,
        }).unwrap();
        library::create(&mut core, "New board", "");
        let stale = finish_fetch(&mut core, &purpose, "old.png", tiny_png(1, 1, [0; 4]));
        assert!(stale.is_empty());
        assert!(core.board().unwrap().items().is_empty());
        assert!(core.busy().is_none());

        let effects = request_url(&mut core, "https://example.com/fail.png", Kind::Image).unwrap();
        let purpose = effects.into_iter().find_map(|e| match e {
            Effect::Fetch { purpose, .. } => Some(purpose),
            _ => None,
        }).unwrap();
        core.dispatch(Event::FileFailed { purpose, message: "Connection closed".into() }, &Default::default());
        assert!(core.busy().is_none());
        assert!(core.media.pending_fetches.is_empty());
    }

    #[test]
    fn shell_file_failures_without_a_fetch_reach_the_user() {
        let (mut core, _, _) = setup();
        library::create(&mut core, "Failures", "");
        let error = |fx: Vec<Effect>| fx.into_iter().find_map(|e| match e {
            Effect::Error(m) => Some(m),
            _ => None,
        });
        let fx = core.dispatch(Event::FileFailed { purpose: "drop".into(), message: "quota".into() }, &Default::default());
        assert_eq!(error(fx).as_deref(), Some("Not enough browser storage left to keep this file."));
        let fx = core.dispatch(Event::FileFailed { purpose: "add-media".into(), message: "too-large".into() }, &Default::default());
        assert_eq!(error(fx).as_deref(), Some("This file is too large for the browser."));
        let fx = core.dispatch(Event::FileFailed { purpose: "drop".into(), message: String::new() }, &Default::default());
        assert_eq!(error(fx).as_deref(), Some("Couldn't add this file."));
        // The core's own `accepts` refusal is already translated text and passes through.
        let refusal = "Unsupported media format";
        let fx = core.dispatch(Event::FileFailed { purpose: "drop".into(), message: refusal.into() }, &Default::default());
        assert_eq!(error(fx).as_deref(), Some(refusal));
        let fx = core.dispatch(Event::FileFailed { purpose: "paste".into(), message: String::new() }, &Default::default());
        let paste = error(fx).expect("paste notice");
        assert!(paste.contains("paste"), "{paste}");
        // A stale URL reply has no pending fetch and stays silent.
        let fx = core.dispatch(Event::FileFailed { purpose: "media-url:999".into(), message: "network".into() }, &Default::default());
        assert!(error(fx).is_none());
        // A pending fetch with a code gets the download text, not the code.
        let effects = request_url(&mut core, "https://example.com/blocked.png", Kind::Image).unwrap();
        let purpose = effects.into_iter().find_map(|e| match e {
            Effect::Fetch { purpose, .. } => Some(purpose),
            _ => None,
        }).unwrap();
        let fx = core.dispatch(Event::FileFailed { purpose, message: "network".into() }, &Default::default());
        assert_eq!(error(fx).as_deref(), Some("Couldn't download the image from example.com."));
    }

    #[test]
    fn replace_media_one_undo() {
        let (mut core, store, _) = setup();
        library::create(&mut core, "Replace test", "");
        let first = tiny_png(20, 10, [200, 10, 10, 255]);
        let second = tiny_png(10, 20, [10, 200, 10, 255]);
        core.dispatch(
            Event::File { purpose: "add-media".into(), name: "before.png".into(), bytes: first.clone() },
            &Default::default(),
        );
        let id = core.selection()[0].clone();
        let mut orig = core.board().unwrap().get(&id).unwrap().clone();
        let hash = orig.asset.clone().unwrap();
        orig.linked_image = Some(ref_editor::LinkedImage {
            for_asset: hash.clone(), preview: hash, binding: core.board.as_mut().unwrap().new_id(),
        });
        library::tests::successful(core.commit_board(Command::Put { items: vec![orig.clone()] }));
        let state = core.ui_state(false, false);
        let pick = core.dispatch(Event::Run(Action::ReplaceMedia), &state);
        assert!(pick.iter().any(|e| matches!(e, Effect::PickFile { purpose, .. } if purpose == "replace")));

        let replaced = core.dispatch(
            Event::File { purpose: "replace".into(), name: "after.png".into(), bytes: second },
            &state,
        );
        assert!(replaced.iter().any(|e| matches!(e, Effect::Notice(m) if m == "Media replaced")));
        let now = core.board().unwrap().get(&id).unwrap();
        assert_eq!(now.name, "after.png");
        assert_ne!(now.asset, orig.asset);
        assert!(now.linked_image.is_none());
        assert!((now.height - orig.width * 2.0).abs() < 1e-6);

        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Undo), &state);
        let undone = core.board().unwrap().get(&id).unwrap();
        assert_eq!(undone.name, "before.png");
        assert_eq!(undone.asset, orig.asset);
        assert_eq!(undone.linked_image, orig.linked_image);
        assert_eq!((undone.width, undone.height), (orig.width, orig.height));

        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::ReplaceMedia), &state);
        let replaced = core.dispatch(
            Event::File { purpose: "replace".into(), name: "same.png".into(), bytes: first },
            &state,
        );
        assert!(replaced.iter().any(|e| matches!(e, Effect::Notice(m) if m == "Media replaced")));
        let same = core.board().unwrap().get(&id).unwrap();
        assert_eq!(same.asset, orig.asset);
        assert!(same.linked_image.is_none());
        core.dispatch(Event::Run(Action::Undo), &state);
        assert_eq!(core.board().unwrap().get(&id).unwrap().linked_image, orig.linked_image);

        // A pick the shell already stored and primed replaces by hash, with no bytes crossing over.
        let board = core.board_id().unwrap().to_owned();
        let third = tiny_png(30, 10, [10, 10, 200, 255]);
        let hash = blake3::hash(&third).to_hex().to_string();
        store.files.borrow_mut().insert(library::blob_path(Some(&board), &hash).unwrap(), third.clone());
        core.prime_media(crate::library::PrimedMedia {
            hash: hash.clone(), mime: "image/png".into(), width: 30., height: 10., size: third.len() as u64, dhash: None, animated: false
        });
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::ReplaceMedia), &state);
        let replaced = core.dispatch(Event::FilePrepared { purpose: "replace".into(), name: "third.png".into(), hash: hash.clone() }, &state);
        assert!(replaced.iter().any(|e| matches!(e, Effect::Notice(m) if m == "Media replaced")), "{replaced:?}");
        let now = core.board().unwrap().get(&id).unwrap();
        assert_eq!((now.name.as_str(), now.asset.as_deref()), ("third.png", Some(hash.as_str())));
        assert!(now.linked_image.is_none());
        assert_eq!(MEDIA_ACCEPT_HEADER, "*/*", "desktop downloads negotiate nothing away from the original");
    }

    #[test]
    fn optimize_and_pack_all_release_the_image_cache() {
        let (mut core, _, _) = setup();
        assert!(optimize_canvas(&core).is_empty(), "Home has no canvas to optimize");
        library::tests::successful(library::create(&mut core, "Optimize", ""));
        assert_eq!(optimize_canvas(&core), vec![Effect::ReleaseImageCache]);

        // Three spread images: pack all arranges them, brings the block into view, restores the selection
        // and releases the cache, in one undoable command.
        let image = |id: &str, x: f64| {
            let mut node = library::item(id, Kind::Image, x, 0.);
            node.width = 100.;
            node.height = 100.;
            node
        };
        library::tests::successful(core.commit_board(Command::Put { items: vec![image("a", 0.), image("b", 500.), image("c", 1000.)] }));
        core.selection = vec!["b".into()];
        core.viewport = [0., 0., 800., 600.];
        core.camera.x = 5000.;
        let effects = pack_all_and_optimize(&mut core);
        assert!(effects.iter().any(|e| matches!(e, Effect::ReleaseImageCache)), "{effects:?}");
        assert!(effects.iter().any(|e| matches!(e, Effect::Items { .. })), "one packed command: {effects:?}");
        assert_eq!(core.selection, vec!["b".to_owned()], "the user's selection is restored");
        assert_ne!(core.camera.x, 5000., "the packed block is brought into view");
        let xs: Vec<f64> = core.board().unwrap().items().into_iter().map(|node| node.x).collect();
        assert!(xs.iter().all(|x| (0.0..800.0).contains(x)), "{xs:?}");
        assert!(xs.iter().copied().fold(f64::NEG_INFINITY, f64::max) < 700., "the spread shrinks: {xs:?}");
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Undo), &state);
        let restored: Vec<f64> = core.board().unwrap().items().into_iter().map(|node| node.x).collect();
        assert!(restored.contains(&1000.), "one undo step restores the packed images: {restored:?}");
    }

    #[test]
    fn manage_images_selects_media_and_reports_missing_files() {
        let (mut core, store, _) = setup();
        library::tests::successful(library::create(&mut core, "Manage", ""));
        assert!(
            matches!(manage_images(&mut core).as_slice(), [Effect::Notice(m), Effect::View] if m == "Add images, GIFs, videos, or web links."),
            "an empty board points at the import entry points"
        );
        let png = tiny_png(8, 6, [10, 20, 30, 255]);
        library::tests::successful(library::file(&mut core, "add-media", "one.png", png.clone()));
        let image = core.selection[0].clone();
        let mut note = library::item("note", Kind::Note, 400., 0.);
        note.text = "caption".into();
        library::tests::successful(core.commit_board(Command::Put { items: vec![note] }));

        let effects = manage_images(&mut core);
        let size = library::format_bytes(png.len() as u64);
        let expected = format!("Manage images: 1 image ({size}).");
        assert!(effects.iter().any(|e| matches!(e, Effect::Notice(m) if m == &expected)), "{effects:?}");
        assert_eq!(core.selection, vec![image.clone()], "only media items are selected");
        assert_eq!(core.dialog, Some(crate::ui::Panel::Layers), "the hierarchy opens to manage them");

        // A blob this device lost adds the relink hint.
        let hash = core.board().unwrap().get(&image).unwrap().asset.clone().unwrap();
        crate::Store::remove(&store, &library::blob_path(core.board_id.as_deref(), &hash).unwrap()).unwrap();
        let effects = manage_images(&mut core);
        assert!(
            effects.iter().any(|e| matches!(e, Effect::Notice(m) if m == "Some media files are missing from this device.")),
            "{effects:?}"
        );
    }

    #[test]
    fn opening_autoplayed_video_turns_sound_on() {
        let (mut core, _, _) = setup();
        library::tests::successful(library::create(&mut core, "V", ""));
        let clip = library::item("v1", Kind::Video, 0., 0.);
        core.board = Some(crate::doc::Board::from_items("V", vec![clip], 42).unwrap());
        core.media.playback.insert("v1".into(), Playback { playing: true, muted: true, auto_muted: true, ..Playback::default() });
        open(&mut core, "v1");
        let pb = &core.media.playback["v1"];
        assert!(pb.playing && !pb.muted && !pb.auto_muted);
        toggle_mute(&mut core, "v1");
        stop(&mut core);
        open(&mut core, "v1");
        assert!(core.media.playback["v1"].muted, "a mute the user chose stays");
    }

    #[test]
    fn all_media_pickers_share_full_extension_list() {
        let (mut core, _, _) = setup();
        library::tests::successful(library::create(&mut core, "Ext test", ""));
        let expected: Vec<String> = MEDIA_EXTENSIONS.iter().map(|s| (*s).to_owned()).collect();
        for ext in ["avif", "heic", "heif", "bmp", "tif", "tiff", "qoi", "svg"] {
            assert!(expected.iter().any(|e| e == ext), "missing {ext}");
        }

        let state = core.ui_state(false, false);
        let dock_fx = core.dispatch(
            crate::Event::Ui(crate::ui::Panel::Dock, "dock:import".into(), crate::ui::Value::Click),
            &state,
        );
        let menu_fx = core.dispatch(
            crate::Event::Ui(crate::ui::Panel::MainMenu, "menu:insert:import".into(), crate::ui::Value::Click),
            &state,
        );
        let ctx_fx = core.dispatch(
            crate::Event::Ui(crate::ui::Panel::ContextMenu, "ctx:import".into(), crate::ui::Value::Click),
            &state,
        );
        crate::panels::import_media::open(&mut core);
        let picker_fx = core.dispatch(
            crate::Event::Ui(crate::ui::Panel::ImportMedia, "import-media:files".into(), crate::ui::Value::Click),
            &state,
        );
        let mut embed = library::item("e1", Kind::Embed, 0., 0.);
        embed.url = Some("https://player.vimeo.com/video/12345".into());
        core.commit_board(Command::Put { items: vec![embed] });
        core.selection = vec!["e1".into()];
        let embed_state = core.ui_state(false, false);
        assert!(embed_state.is_media);
        assert!(crate::action::enabled(crate::action::Action::ReplaceMedia, &embed_state));
        assert!(crate::action::enabled(crate::action::Action::ToggleMediaPlay, &embed_state));
        assert!(crate::action::enabled(crate::action::Action::OpenPlayer, &embed_state));
        let replace_fx = core.dispatch(crate::Event::Run(crate::action::Action::ReplaceMedia), &embed_state);
        let open_fx = core.dispatch(crate::Event::Run(crate::action::Action::OpenPlayer), &embed_state);
        assert!(open_fx.iter().any(|e| matches!(e, Effect::OpenUrl(u) if u == "https://player.vimeo.com/video/12345")));

        for fx in [dock_fx, menu_fx, ctx_fx, picker_fx, replace_fx] {
            let exts = fx
                .into_iter()
                .find_map(|e| match e {
                    Effect::PickFile { extensions, .. } => Some(extensions),
                    _ => None,
                })
                .expect("expected PickFile");
            assert_eq!(exts, expected);
        }
    }

    #[test]
    fn transfer_scale_keeps_the_zoom_ratio_for_a_degenerate_selection() {
        // A selection with no measured side cannot be capped, but it still keeps its on-screen size.
        assert_eq!(transfer_scale(1.0, [0.0, 100.0], [0.0, 0.0, 1600.0, 1200.0], 0.5), 2.0);
        assert_eq!(transfer_scale(2.0, [100.0, 0.0], [0.0, 0.0, 1600.0, 1200.0], 4.0), 0.5);
        // Only an invalid zoom falls back to 1.0.
        assert_eq!(transfer_scale(0.0, [100.0, 100.0], [0.0, 0.0, 1600.0, 1200.0], 0.5), 1.0);
        assert_eq!(transfer_scale(1.0, [100.0, 100.0], [0.0, 0.0, 1600.0, 1200.0], f64::NAN), 1.0);
        // A valid selection still caps at 90% of the viewport.
        assert_eq!(transfer_scale(1.0, [200.0, 150.0], [0.0, 0.0, 100.0, 80.0], 0.5), 0.9);
    }

    #[test]
    fn capture_always_embeds_even_when_default_storage_is_link() {
        use crate::Store as _;
        let (mut core, store, _now) = library::tests::setup();
        library::tests::successful(library::create(&mut core, "Cap", ""));
        let board = core.board_id().unwrap().to_owned();
        let _ = core.settings.set(
            crate::linked_images::SETTING_KEY,
            settings::Value::Text("link".into()),
        );
        assert_eq!(crate::linked_images::storage_for_import(&core), crate::linked_images::Storage::Link);

        let img = image::RgbaImage::from_pixel(8, 8, image::Rgba([40, 50, 60, 255]));
        let mut cur = std::io::Cursor::new(Vec::new());
        img.write_to(&mut cur, image::ImageFormat::Png).unwrap();
        let bytes = cur.into_inner();
        let h = blake3::hash(&bytes).to_hex().to_string();
        core.dispatch(
            crate::Event::File { purpose: "capture".into(), name: "shot.png".into(), bytes },
            &Default::default(),
        );
        let node = core.board().unwrap().items()[0].clone();
        assert!(node.linked_image.is_none(), "capture must embed");
        assert!(store.read(&library::blob_path(Some(&board), &h).unwrap()).is_some());
        assert_eq!(crate::linked_images::read_links(&store, &board).0.links.len(), 0);
    }
}

/// A playback readout drawn on a video item (`23-media-player.html`: `.video-badge`).
pub struct Badge {
    /// Screen rect of the item.
    pub rect: [f64; 4],
    /// "Playing" or "Paused".
    pub state: &'static str,
    /// Whether the item is actively playing (drives the status dot colour).
    pub playing: bool,
    /// "0:08 / 0:18".
    pub text: String,
}

impl Core {
    /// Playback readouts for video items whose decoder has reported progress. A GIF carries none: it would cover the art.
    pub fn media_badges(&self) -> Vec<Badge> {
        if self.waiting_for_access() { return Vec::new(); }
        if self.board.is_none() { return Vec::new(); }
        let mut out = Vec::new();
        for (id, pb) in &self.media.playback {
            let Some(item) = self.render_item_by_id(id) else { continue };
            if pb.duration <= 0.0 || !self.modes().shows(&item) { continue }
            let rect = self.screen_rect(&item);
            if rect[2] < 120. || rect[3] < 60. { continue }
            if item.kind == Kind::Video {
                out.push(Badge {
                    rect, state: if pb.playing { "Playing" } else { "Paused" },
                    playing: pb.playing,
                    text: format!("{} / {}", format_time(pb.time), format_time(pb.duration)),
                });
            }
        }
        out.sort_by(|a, b| a.rect[1].total_cmp(&b.rect[1]).then(a.rect[0].total_cmp(&b.rect[0])));
        out
    }
}

// ---- v2 entry points (`v2-media-url`; docs/plans/2026-12-02-v2.md §2.1, #34) ----

/// Default frame step for video items when the decoder does not report frame rate (30 fps).
const VIDEO_FRAME_STEP: f64 = 1.0 / 30.0;

fn target_playable_id(core: &Core) -> Option<String> {
    let board = core.board.as_ref()?;
    if let [single] = core.selection.as_slice()
        && let Some(item) = board.get(single)
        && matches!(item.kind, Kind::Gif | Kind::Video)
    {
        return Some(item.id.clone());
    }
    if let Some(found) = core.selection.iter().find_map(|id| {
        board
            .get(id)
            .filter(|it| matches!(it.kind, Kind::Gif | Kind::Video))
            .map(|it| it.id.clone())
    }) {
        return Some(found);
    }
    core.media
        .active
        .as_deref()
        .and_then(|id| board.get(id))
        .filter(|it| matches!(it.kind, Kind::Gif | Kind::Video))
        .map(|it| it.id.clone())
}

/// `PrevFrame` / `NextFrame`: step the selected (or active) GIF, animated WebP, or video by `delta` frames.
pub fn step_frame(core: &mut Core, delta: i32) -> Vec<Effect> {
    let Some(id) = target_playable_id(core) else {
        return Vec::new();
    };
    step_frame_id(core, &id, delta)
}

/// Step a specific GIF, animated WebP, or video item by `delta` frames, pausing playback and wrapping at ends.
pub(crate) fn step_frame_id(core: &mut Core, id: &str, delta: i32) -> Vec<Effect> {
    let (kind, asset_duration) = {
        let Some(item) = core.board.as_ref().and_then(|b| b.get(id)) else {
            return Vec::new();
        };
        if !matches!(item.kind, Kind::Gif | Kind::Video) {
            return Vec::new();
        }
        let dur = item
            .asset
            .as_deref()
            .and_then(|hash| core.library.assets.get(hash))
            .and_then(|asset| asset.duration);
        (item.kind, dur)
    };
    let pb = core.media.playback.entry(id.to_owned()).or_insert_with(|| Playback {
        muted: kind != Kind::Video,
        ..Playback::default()
    });
    if pb.duration <= 0.0 && let Some(dur) = asset_duration {
        pb.duration = dur;
    }
    pb.playing = false;
    match kind {
        Kind::Gif => {
            if pb.duration >= 1.0 {
                let total = pb.duration.round().max(1.0) as i64;
                let cur = (pb.time.floor() as i64).clamp(0, total - 1);
                let next = (cur + i64::from(delta)).rem_euclid(total);
                pb.time = next as f64;
            } else {
                pb.time = (pb.time + f64::from(delta)).max(0.0);
            }
        }
        Kind::Video => {
            let step = f64::from(delta) * VIDEO_FRAME_STEP;
            if pb.duration > 0.0 {
                let next = pb.time + step;
                pb.time = if next < 0.0 {
                    (pb.duration + next).rem_euclid(pb.duration)
                } else if next >= pb.duration {
                    0.0
                } else {
                    next
                };
            } else {
                pb.time = (pb.time + step).max(0.0);
            }
        }
        _ => {}
    }
    vec![pb.seek_effect(id, pb.time), Effect::View]
}

/// `CopyFrame`: ask the shell for the current frame (`Effect::ExtractMediaFrame`).
pub fn copy_frame(core: &mut Core) -> Vec<Effect> {
    let Some(id) = target_playable_id(core) else {
        return Vec::new();
    };
    copy_frame_id(core, &id)
}

pub(crate) fn copy_frame_id(core: &mut Core, id: &str) -> Vec<Effect> {
    if !core.caps.allows(crate::action::Action::CopyFrame) {
        return Vec::new();
    }
    extract_frame_id(core, id, false)
}

pub(crate) fn extract_frame_id(core: &mut Core, id: &str, drag_out: bool) -> Vec<Effect> {
    if drag_out && (!core.caps.edit || sync::read_only(core)) {
        return vec![Effect::Error(tr("You have view access to this board.").into_owned())];
    }
    let Some(item) = core.board.as_ref().and_then(|b| b.get(id)) else {
        return Vec::new();
    };
    if !matches!(item.kind, Kind::Gif | Kind::Video) || item.asset.is_none() {
        return Vec::new();
    }
    vec![Effect::ExtractMediaFrame { id: id.to_owned(), drag_out }]
}

fn frame_item_name(source_name: &str) -> String {
    let trimmed = source_name.trim();
    if trimmed.is_empty() {
        return "frame.png".into();
    }
    let stem = match trimmed.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem,
        _ => trimmed,
    };
    format!("{stem}-frame.png")
}

/// `Event::FramePng`: the shell extracted a frame; copy it to clipboard or place it as a static PNG item.
pub fn on_frame_png(core: &mut Core, id: String, bytes: Vec<u8>, drag_out: bool) -> Vec<Effect> {
    if !drag_out {
        if !core.caps.allows(crate::action::Action::CopyFrame) {
            return Vec::new();
        }
        if bytes.is_empty() || library::probe_media(&bytes).is_none() {
            return vec![Effect::Error(tr("Couldn't extract frame.").into_owned())];
        }
        return vec![Effect::CopyImage { bytes, mime: "image/png".into(), text: String::new() }];
    }
    if !core.caps.edit || sync::read_only(core) {
        return vec![Effect::Error(tr("You have view access to this board.").into_owned())];
    }
    if core.board.is_none() {
        return Vec::new();
    }
    if let Err(msg) = library::validate_media_bytes(core, &bytes) {
        return vec![Effect::Error(msg)];
    }
    let source = core.board.as_ref().and_then(|b| b.get(&id).cloned());
    let name = source.as_ref().map_or_else(|| "frame.png".into(), |s| frame_item_name(&s.name));
    let asset = match library::store_blob(core, &name, &bytes) {
        Ok(asset) => asset,
        Err(err) => return vec![Effect::Error(err.to_string())],
    };
    if let Err(err) = library::flush_assets(core) {
        return vec![Effect::Error(err.to_string())];
    }
    let nearest = default_nearest_sampling(core);
    let paste_target = core.paste_at.take();
    let fallback_center = core.camera.to_world(core.viewport_center());
    let gap = f64::from(crate::theme::ARRANGE_GAP) / core.camera.zoom.max(1e-6);
    let mut node = {
        let board = core.board.as_mut().unwrap();
        let mut node = library::item(&board.new_id(), Kind::Image, 0.0, 0.0);
        node.width = asset.width;
        node.height = asset.height;
        node.name = name;
        node.asset = Some(asset.id);
        node.nearest = nearest;
        node.z = board.items().iter().map(|n| n.z).fold(0.0f64, f64::max) + 1.0;
        node
    };
    if let Some(pt) = paste_target {
        node.x = pt[0] - node.width / 2.0;
        node.y = pt[1] - node.height / 2.0;
    } else if let Some(src) = source {
        node.x = src.x + src.width + gap;
        node.y = src.y;
    } else {
        node.x = fallback_center[0] - node.width / 2.0;
        node.y = fallback_center[1] - node.height / 2.0;
    }
    let new_id = node.id.clone();
    let select = select_new_images(core);
    let mut effects = core.commit_board(Command::Put { items: vec![node] });
    if select && !effects.iter().any(|e| matches!(e, Effect::Error(_))) {
        core.selection = vec![new_id];
        if !effects.contains(&Effect::Selection) {
            effects.push(Effect::Selection);
        }
    }
    if !effects.contains(&Effect::View) {
        effects.push(Effect::View);
    }
    effects
}
