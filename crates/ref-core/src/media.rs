//! Media playback state, URL fetching, replacement, source links, and sample board helpers.
use crate::i18n::{tr, trf};
use crate::{Core, Effect, camera, library, settings, sync};
use anyhow::{Result, ensure};
use ref_editor::{Command, Kind, Node};
use std::collections::BTreeMap;

/// File extensions offered when picking local media or replacing an existing media item.
pub const MEDIA_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "webp", "gif", "avif", "bmp", "tif", "tiff", "qoi", "mp4", "webm",
];

/// Playback rates cycled by the media player speed button.
pub const SPEEDS: [f64; 4] = [0.5, 1.0, 1.5, 2.0];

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
    /// Playback speed multiplier (`0.5`, `1.0`, `1.5`, or `2.0`).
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

/// Accept header sent by shell URL downloads.
pub const MEDIA_ACCEPT_HEADER: &str = "image/avif,image/webp,image/apng,image/*,video/*,*/*;q=0.8";

/// Default size for a newly placed hosted video embed item.
pub const EMBED_WIDTH: f64 = 480.0;
/// Default height for a newly placed hosted video embed item.
pub const EMBED_HEIGHT: f64 = 270.0;

/// Largest share of the viewport (each side) a freshly placed drop may cover on screen.
pub const PLACE_SCREEN_SHARE: f64 = 0.9;

/// World scale for media placed by a drop, paste, picker or URL fetch.
///
/// A picture lands at its own pixel size ON SCREEN whatever the zoom (a retina screenshot shows
/// big, a thumbnail small), like PureRef: on a zoomed-out board it is not lost as a speck, and
/// zoomed in it does not fill the view. A drop too big for the view shrinks to fit
/// [`PLACE_SCREEN_SHARE`] of it. Every item in `sizes` takes one common factor, from the
/// largest, so a batch keeps its relative sizes; aspect ratios are untouched.
pub(crate) fn placement_scale(core: &Core, sizes: &[(f64, f64)]) -> f64 {
    let valid = |side: &f64| side.is_finite() && *side > 0.0;
    let max_w = sizes.iter().map(|(w, _)| *w).filter(valid).fold(0.0f64, f64::max);
    let max_h = sizes.iter().map(|(_, h)| *h).filter(valid).fold(0.0f64, f64::max);
    if max_w <= 0.0 || max_h <= 0.0 {
        return 1.0;
    }
    let zoom = core.camera.zoom.max(1e-6);
    // On-screen factor: 1 = the picture's own pixels.
    let mut screen = 1.0f64;
    let [_, _, vw, vh] = core.viewport;
    if vw.is_finite() && vh.is_finite() && vw > 0.0 && vh > 0.0 {
        screen = screen.min(vw * PLACE_SCREEN_SHARE / max_w).min(vh * PLACE_SCREEN_SHARE / max_h);
    }
    screen / zoom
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
    /// True after an HTML response already yielded `og:image` / `twitter:image` candidates (prevents loops).
    pub og_tried: bool,
    /// Thumbnail bytes the payload already had, placed if every URL fails (Google grid cards).
    pub local_fallback: Option<crate::drop::DropFile>,
    /// Board open when the fetch was requested. A reply for another board cannot reference the blob it
    /// stored (and its placement point belongs to a board the user has left), so it is dropped instead
    /// of landing on whatever board is open now.
    pub board: Option<String>,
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
    /// Unlocked selected media IDs waiting for `Event::File { purpose: "replace", .. }`.
    pub replace_targets: Vec<String>,
    /// In-flight URL downloads keyed by their `Effect::Fetch` purpose token.
    pub pending_fetches: BTreeMap<String, PendingFetch>,
    /// Active multi-item drop batches awaiting async URL downloads.
    pub drop_batches: BTreeMap<u64, DropBatch>,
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

/// Format a playback speed multiplier as `"0.5×"`, `"1×"`, `"1.5×"`, or `"2×"`.
pub fn format_speed(speed: f64) -> String {
    if (speed - 0.5).abs() < 0.01 {
        "0.5×".into()
    } else if (speed - 1.5).abs() < 0.01 {
        "1.5×".into()
    } else if (speed - 2.0).abs() < 0.01 {
        "2×".into()
    } else {
        "1×".into()
    }
}

/// Return the next playback rate in the `0.5 → 1 → 1.5 → 2 → 0.5` cycle.
pub fn next_speed(speed: f64) -> f64 {
    if (speed - 0.5).abs() < 0.01 {
        1.0
    } else if (speed - 1.0).abs() < 0.01 {
        1.5
    } else if (speed - 1.5).abs() < 0.01 {
        2.0
    } else {
        0.5
    }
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

/// Seek `id` to `time` (seconds for video, frame index for GIF), clamped to `[0, duration]`.
pub fn seek(core: &mut Core, id: &str, time: f64) -> Vec<Effect> {
    if !time.is_finite() {
        return Vec::new();
    }
    let is_gif = core.board.as_ref().and_then(|b| b.get(id)).is_some_and(|it| it.kind == Kind::Gif);
    let pb = core.media.playback.entry(id.to_owned()).or_default();
    let limit = if is_gif && pb.duration > 0.0 { (pb.duration - 1.0).max(0.0) } else { pb.duration };
    pb.time = if pb.duration > 0.0 { time.clamp(0.0, limit) } else { time.max(0.0) };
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

/// Cycle playback speed for `id` through `0.5× → 1× → 1.5× → 2×`.
pub fn cycle_speed(core: &mut Core, id: &str) -> Vec<Effect> {
    let pb = core.media.playback.entry(id.to_owned()).or_default();
    pb.speed = next_speed(pb.speed);
    vec![pb.effect(id), Effect::View]
}

/// Stop the active media item and dismiss the floating player bar.
pub fn stop(core: &mut Core) -> Vec<Effect> {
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
    core.media.replace_targets.clear();
    core.media.pending_fetches.clear();
    core.media.drop_batches.clear();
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
        effects.push(Effect::View);
    }
    effects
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
    let target_ids = std::mem::take(&mut core.media.replace_targets);
    if target_ids.is_empty() {
        return Vec::new();
    }
    let result = (|| -> Result<Vec<Effect>> {
        ensure!(!sync::read_only(core), "{}", tr("You have view access to this board."));
        ensure!(core.board.is_some(), "{}", tr("Open a board before replacing media."));
        library::validate_media_bytes(core, &bytes).map_err(anyhow::Error::msg)?;
        let asset = library::store_blob(core, name, &bytes)?;
        let kind = if asset.mime == "image/gif" {
            Kind::Gif
        } else if asset.mime.starts_with("video/") {
            Kind::Video
        } else {
            Kind::Image
        };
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
            pending.local_fallback,
        ) {
            return Some(fx);
        }
        return None;
    }
    None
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
        to_put = existing;
        to_put.push(node);
        let gap = f64::from(crate::theme::ARRANGE_GAP) / core.camera.zoom.max(1e-6);
        crate::arrange::pack_centered(&mut to_put, anchor, gap);
        selection = to_put.iter().map(|n| n.id.clone()).collect();
    } else {
        let scale = placement_scale(core, &[native_media_size(core, &node)]);
        scale_media_node(core, &mut node, scale);
        node.x = center[0] - node.width / 2.0;
        node.y = center[1] - node.height / 2.0;
        to_put.push(node);
    }
    let Some(board) = core.board.as_mut() else { return Vec::new() };
    match board.commit(Command::Put { items: to_put }) {
        Ok(change) => {
            core.library.dirty = true;
            core.selection = selection;
            vec![
                Effect::Items { changed: change.changed, deleted: change.deleted },
                Effect::Selection,
                Effect::View,
            ]
        }
        Err(err) => vec![Effect::Error(err.to_string()), Effect::View],
    }
}

/// Validate a direct `http://` or `https://` media URL and ask the shell to fetch it via [`Effect::Fetch`].
pub fn request_url(core: &mut Core, raw_url: &str, kind: Kind) -> Result<Vec<Effect>, String> {
    let valid = validate_http_url(raw_url)?;
    let mut expanded = crate::drop::expand_high_res_urls(&valid);
    let primary = if expanded.is_empty() { valid } else { expanded.remove(0) };
    request_url_with_options(core, &primary, kind, None, expanded, None)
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
    request_url_inner(core, raw_url, kind, target, fallbacks, batch, false, None)
}

/// Like [`request_url_with_options`], keeping thumbnail bytes to place when every URL fails.
pub(crate) fn request_url_with_fallback(
    core: &mut Core,
    raw_url: &str,
    kind: Kind,
    target: Option<[f64; 2]>,
    fallbacks: Vec<String>,
    batch: Option<u64>,
    local_fallback: Option<crate::drop::DropFile>,
) -> Result<Vec<Effect>, String> {
    request_url_inner(core, raw_url, kind, target, fallbacks, batch, false, local_fallback)
}

fn request_url_inner(
    core: &mut Core,
    raw_url: &str,
    kind: Kind,
    target: Option<[f64; 2]>,
    fallbacks: Vec<String>,
    batch: Option<u64>,
    og_tried: bool,
    local_fallback: Option<crate::drop::DropFile>,
) -> Result<Vec<Effect>, String> {
    let url = validate_http_url(raw_url)?;
    if sync::read_only(core) {
        return Err(tr("You have view access to this board.").into_owned());
    }
    if core.board.is_none() {
        return Err(tr("Open a board before adding media.").into_owned());
    }
    core.media.next_fetch = core.media.next_fetch.wrapping_add(1).max(1);
    let purpose = format!("media-url:{}", core.media.next_fetch);
    core.media.pending_fetches.insert(
        purpose.clone(),
        PendingFetch { url: url.clone(), kind, target, fallbacks, batch, og_tried, local_fallback, board: core.board_id.clone() },
    );
    core.media.busy = Some(tr("Fetching media…").into_owned());
    Ok(vec![Effect::Fetch { url, purpose }, Effect::View])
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
    width: f64,
    height: f64,
    hint: Kind,
    target: Option<[f64; 2]>,
    batch: Option<u64>,
    max_bytes: u64,
) -> Result<Vec<Effect>> {
    ensure!(!sync::read_only(core), "{}", tr("You have view access to this board."));
    ensure!(core.board.is_some(), "{}", tr("Open a board before adding media."));
    library::validate_media_size_with_limit(bytes.len() as u64, max_bytes).map_err(anyhow::Error::msg)?;
    ensure!(library::is_supported_media_mime(mime), "{}", download_error(url, None));
    if library::is_supported_image_mime(mime) {
        library::validate_image_pixels_for(core, width, height).map_err(anyhow::Error::msg)?;
    }
    let label = if !name.trim().is_empty() { name.trim().to_owned() } else { url_filename(url) };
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

/// Turn a stored board asset into a placed fetched item (kind, duplicate check, node, placement).
fn place_asset_media(
    core: &mut Core,
    url: &str,
    label: &str,
    asset: library::Asset,
    hint: Kind,
    target: Option<[f64; 2]>,
    batch: Option<u64>,
) -> Vec<Effect> {
    let kind = if asset.mime == "image/gif" {
        Kind::Gif
    } else if asset.mime.starts_with("video/") {
        Kind::Video
    } else {
        match hint {
            Kind::Gif if asset.mime == "image/gif" => Kind::Gif,
            _ => Kind::Image,
        }
    };
    let existing_dup = crate::dedup::find_existing_match(
        core,
        &asset.id,
        asset.dhash,
        matches!(kind, Kind::Image | Kind::Gif),
    );
    let board = core.board.as_mut().unwrap();
    let mut node = library::item(&board.new_id(), kind, 0.0, 0.0);
    node.width = asset.width;
    node.height = asset.height;
    node.name = label.to_owned();
    node.asset = Some(asset.id);
    node.url = Some(url.to_owned());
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
        return discard_stale_fetch(core, purpose, pending.batch);
    }
    let mut bytes = bytes;
    let mut name = name.to_owned();
    let (mut mime, mut width, mut height) = library::sniff_mime_and_dims(&bytes);
    let mut is_media = library::is_supported_media_mime(&mime);
    if !is_media && !sync::read_only(core) && core.board.is_some() {
        if !pending.og_tried && looks_like_html(&bytes) {
            let head = &bytes[..bytes.len().min(512 * 1024)];
            let html = String::from_utf8_lossy(head);
            let og_urls = crate::drop::extract_og_images(&html, Some(&pending.url));
            if !og_urls.is_empty() {
                let mut next = Vec::new();
                for og in og_urls {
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
    // Every URL was exhausted: keep the thumbnail bytes the drop arrived with.
    if !is_media
        && pending.fallbacks.is_empty()
        && let Some(file) = pending.local_fallback.take()
    {
        bytes = file.bytes;
        name = file.name;
        let (next_mime, next_width, next_height) = library::sniff_mime_and_dims(&bytes);
        mime = next_mime;
        width = next_width;
        height = next_height;
        is_media = library::is_supported_media_mime(&mime);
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
        width,
        height,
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
        return discard_stale_fetch(core, purpose, batch);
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
fn discard_stale_fetch(core: &mut Core, purpose: &str, batch: Option<u64>) -> Vec<Effect> {
    core.media.pending_fetches.remove(purpose);
    if core.sync.import_media.fetching.as_deref() == Some(purpose) {
        core.sync.import_media.fetching = None;
    }
    prune_finished_batch(core, batch);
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
        && let Some(file) = pending.local_fallback.clone()
    {
        let (mime, width, height) = library::sniff_mime_and_dims(&file.bytes);
        if library::is_supported_media_mime(&mime) {
            let result = place_fetched_media(
                core,
                &pending.url,
                &file.name,
                file.bytes,
                &mime,
                width,
                height,
                pending.kind,
                pending.target,
                pending.batch,
                core.media_limits.max_file_bytes,
            );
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
            thumbnail.map(|bytes| crate::drop::DropFile { name: "thumb.png".into(), bytes }),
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
            hash: hash.clone(), mime: "image/png".into(), width: 8., height: 5., size: bytes.len() as u64, dhash: None,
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
            hash: hash.clone(), mime: "image/png".into(), width: 4., height: 3., size: bytes.len() as u64, dhash: None,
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
        let (mut core, _, _) = setup();
        library::create(&mut core, "Replace test", "");
        let first = tiny_png(20, 10, [200, 10, 10, 255]);
        let second = tiny_png(10, 20, [10, 200, 10, 255]);
        core.dispatch(
            Event::File { purpose: "add-media".into(), name: "before.png".into(), bytes: first },
            &Default::default(),
        );
        let id = core.selection()[0].clone();
        let orig = core.board().unwrap().get(&id).unwrap().clone();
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
        assert!((now.height - orig.width * 2.0).abs() < 1e-6);

        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Undo), &state);
        let undone = core.board().unwrap().get(&id).unwrap();
        assert_eq!(undone.name, "before.png");
        assert_eq!(undone.asset, orig.asset);
        assert_eq!((undone.width, undone.height), (orig.width, orig.height));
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
        for ext in ["avif", "bmp", "tif", "tiff", "qoi"] {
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
}

/// A playback readout drawn on a GIF or video item (`23-media-player.html`: `.video-badge`, `.gif-badge`).
pub struct Badge {
    /// Screen rect of the item.
    pub rect: [f64; 4],
    /// A video's state word ("Playing" or "Paused"); `None` for a GIF.
    pub state: Option<&'static str>,
    /// Whether the item is actively playing (drives the status dot colour).
    pub playing: bool,
    /// "0:08 / 0:18" for a video, "GIF Frame 14/24" for a GIF.
    pub text: String,
}

impl Core {
    /// Playback readouts for GIF and video items whose decoder has reported progress.
    pub fn media_badges(&self) -> Vec<Badge> {
        if self.waiting_for_access() { return Vec::new(); }
        if self.board.is_none() { return Vec::new(); }
        let mut out = Vec::new();
        for (id, pb) in &self.media.playback {
            let Some(item) = self.render_item_by_id(id) else { continue };
            if pb.duration <= 0.0 || !self.modes().shows(&item) { continue }
            let rect = self.screen_rect(&item);
            if rect[2] < 120. || rect[3] < 60. { continue }
            match item.kind {
                Kind::Video => out.push(Badge {
                    rect, state: Some(if pb.playing { "Playing" } else { "Paused" }),
                    playing: pb.playing,
                    text: format!("{} / {}", format_time(pb.time), format_time(pb.duration)),
                }),
                Kind::Gif => out.push(Badge {
                    rect, state: None, playing: pb.playing,
                    text: format!("GIF Frame {}/{}", (pb.time as u64 + 1).min(pb.duration as u64), pb.duration as u64),
                }),
                _ => {}
            }
        }
        out.sort_by(|a, b| a.rect[1].total_cmp(&b.rect[1]).then(a.rect[0].total_cmp(&b.rect[0])));
        out
    }
}
