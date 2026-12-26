//! `miref-web`: WebAssembly glue implementing the `App` contract of `web/src/api.ts`.
//!
//! Runs `ref-core`, `ref-scene`, `ref-sync` (relay-only, `BlobPolicy::Visible`, serving blobs only
//! as an editor) and `ref-text` on the browser main thread with zero feature logic in TypeScript.
pub mod device;
pub mod host;
pub mod input;
pub mod media;
pub mod store;
pub mod sync_bridge;
pub mod theme_css;

use crate::device::WebDevice;
use crate::host::{HostPort, ParsedStartOptions};
use crate::input::{chars_to_utf16, decode_button, decode_mods, decode_pressure, is_pen_eraser, normalize_key, utf16_to_chars};
use crate::store::{MemStore, StoreState};
use crate::sync_bridge::{NetAction, ServeScope, SyncBridge};
use ref_core::action::Action;
use ref_core::gesture::{Pointer, Wheel};
use ref_core::keys::Chord;
use ref_core::ui::{Panel, Value as UiValue};
use ref_core::drop::{DropFile, DropItem, DropPayload, PreparedDropFile, PreparedDropPayload};
use ref_core::{Capabilities, Core, Effect, Event, Store, auth, net};

/// Phone breakpoint of the web shell (`web/src/ui/PanelHost.svelte` `isPhone`, keep both equal): narrower than
/// 600 px, or a phone on its side (lower than 500 px and narrower than a desktop window). The core then builds its
/// compact phone panels (spec 2026-11-22).
pub fn compact_layout(width: f64, height: f64) -> bool {
    width < 600.0 || (height < 500.0 && width < 1024.0)
}
use ref_scene::{ModeKey, SceneBuilder, mode_key};
use serde::Serialize;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

#[cfg(any(target_arch = "wasm32", test))]
async fn deliver_screen_color(
    inner: std::rc::Weak<RefCell<AppCore>>,
    request: u32,
    color: Option<String>,
    available: bool,
) -> Option<Rc<RefCell<AppCore>>> {
    let inner = inner.upgrade()?;
    inner.borrow_mut().screen_color(request, color.as_deref(), available);
    Some(inner)
}

/// Panels a viewer shell draws (spec 6.3); `overlay` carries the focus-mode exit button.
const VIEWER_PANELS: [Panel; 14] = [
    Panel::TopBar,
    Panel::Camera,
    Panel::Pages,
    Panel::Minimap,
    Panel::Toasts,
    Panel::Share,
    Panel::Comments,
    Panel::ItemComments,
    Panel::Selection,
    Panel::Slideshow,
    Panel::Player,
    Panel::Empty,
    Panel::Overlay,
    Panel::Palette,
];

/// Panels an editor shell draws (spec 6.2). Not in step 2: library, versions, LAN, gallery,
/// shortcuts, about and tables.
const EMBED_HIDDEN: [Panel; 8] = [
    Panel::TopBar, Panel::MainMenu, Panel::Share, Panel::Comments, Panel::ItemComments, Panel::Pages, Panel::Slideshow,
    Panel::Empty,
];
const EDITOR_PANELS: [Panel; 26] = [
    Panel::TopBar,
    Panel::Dock,
    Panel::Selection,
    Panel::ContextMenu,
    Panel::Properties,
    Panel::Layers,
    Panel::MainMenu,
    Panel::Settings,
    Panel::ImportMedia,
    Panel::ImportProgress,
    Panel::ImportChoice,
    Panel::Camera,
    Panel::Pages,
    Panel::Minimap,
    Panel::Toasts,
    Panel::Share,
    Panel::Comments,
    Panel::ItemComments,
    Panel::Slideshow,
    Panel::Player,
    Panel::Empty,
    Panel::Overlay,
    Panel::Palette,
    Panel::ManageImages,
    Panel::ExportImages,
    Panel::HelpOverlay,
];

/// Shell effects returned by `App.takeEffects()`, matching `ShellEffect` in `web/src/api.ts`.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ShellEffect {
    OpenUrl { url: String },
    AuthSignIn { url: String },
    AuthCancel,
    Copy { text: String },
    Fullscreen { on: bool },
    WakeLock { on: bool },
    Title { text: String },
    /// `Effect::Media`: playback state for one GIF/video item (the `<video>` pool applies it).
    Media {
        id: String,
        /// Blob hash of the item's media (the `<video>` pool is keyed by asset; TS never reads the document).
        asset: Option<String>,
        playing: bool,
        time: f64,
        seek: Option<f64>,
        looping: bool,
        muted: bool,
        volume: f64,
        speed: f64,
    },
    /// `Effect::BeginEdit`: open the hidden text area on `text` with this selection (UTF-16 offsets).
    BeginEdit {
        id: String,
        text: String,
        #[serde(rename = "selStart")]
        sel_start: usize,
        #[serde(rename = "selEnd")]
        sel_end: usize,
    },
    /// The core moved the caret or selection (UTF-16 offsets into the text area's value).
    TextSelection { start: usize, end: usize },
    EndEdit,
    PickScreenColor { request: u32 },
    PickFile { purpose: String, extensions: Vec<String>, multiple: bool },
    ReadClipboard,
    Fetch { url: String, purpose: String },
    /// `Effect::MakeSmall`: answered with `smallMade`.
    MakeSmall { board: String, assets: Vec<String> },
    FocusUi { id: Option<String> },
    /// `Effect::CopyRich`: ONE clipboard item with the MiRef text and/or a Pixi-rendered PNG.
    CopyRich {
        text: String,
        /// Selection render for the live Pixi renderer; `None` copies text only.
        render: Option<PngRender>,
    },
    /// `Effect::ExtractMediaFrame`: read the current frame of a GIF/animated WebP/video item as a PNG and
    /// answer with `App.framePng(id, bytes, dragOut)`.
    ExtractFrame {
        id: String,
        /// Blob hash of the item's media, so the shell finds the decoded player without reading the document.
        asset: Option<String>,
        #[serde(rename = "dragOut")]
        drag_out: bool,
    },
    /// `Effect::ConfigurePerf`: the CPU share (`cpuAllocationPct`) the media worker pool may use.
    ConfigurePerf {
        #[serde(rename = "cpuPct")]
        cpu_pct: u8,
    },
    /// `Effect::CopyImage`: put one PNG on the clipboard, with no MiRef text payload.
    CopyImage { png: Vec<u8> },
    /// `Effect::RenderPng`: render the selection on the live Pixi renderer and download as PNG.
    RenderPng { name: String, render: PngRender },
    /// `Effect::SaveFile`: offer the bytes to the browser as one download.
    Download { name: String, bytes: Vec<u8> },
    /// `Effect::SaveFileAs`: ask for a file name, download under that name, and rename the board to its stem.
    DownloadAs { name: String, bytes: Vec<u8>, prompt: String },
    /// `Effect::SaveFiles`: download each file (web has no folder picker and no zip dependency).
    DownloadFiles { files: Vec<(String, Vec<u8>)> },
    /// `Effect::ImageOutputs`: per-image downloads or one clipboard image the shell reads from its blob store
    /// (edits rendered in a worker), so originals never pass through WASM memory.
    ImageOutputs {
        clipboard: bool,
        text: String,
        items: Vec<WebImageOutput>,
        /// Clipboard only: render used when the original is not stored locally.
        fallback: Option<PngRender>,
    },
}

/// One per-image output for the web shell, matching `ImageOutput` in `web/src/api.ts`.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WebImageOutput {
    pub board: String,
    pub hash: String,
    pub mime: String,
    pub name: String,
    /// `None`: the blob's exact bytes. `Some`: a PNG rendered from it with these edits.
    pub edit: Option<WebEdit>,
}

/// Pixel edits of one output (`ref_core::export::EditSnapshot`), matching `ImageEdit` in `web/src/api.ts`.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WebEdit {
    pub crop: [f64; 4],
    pub shape: ref_editor::CropShape,
    pub mask: Option<Vec<[f64; 2]>>,
    pub flip_x: bool,
    pub flip_y: bool,
    pub grayscale: bool,
    pub adjust: Option<ref_editor::ImageAdjust>,
}

impl From<ref_core::export::ImageOutput> for WebImageOutput {
    fn from(out: ref_core::export::ImageOutput) -> Self {
        Self {
            board: out.board,
            hash: out.hash,
            mime: out.mime,
            name: out.name,
            edit: out.edit.map(|e| WebEdit {
                crop: e.crop,
                shape: e.shape,
                mask: e.mask,
                flip_x: e.flip_x,
                flip_y: e.flip_y,
                grayscale: e.grayscale,
                adjust: e.adjust,
            }),
        }
    }
}

/// World-space selection render request for the web shell's PixiJS renderer.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PngRender {
    /// World-space rectangle `[x, y, width, height]` to render.
    pub rect: [f64; 4],
    /// Output pixel scale factor (pixels per world unit).
    pub scale: f64,
    /// Scene body node IDs (`WORLD` children) to draw, or empty to draw every visible board item.
    pub node_ids: Vec<u32>,
}

/// `App.pending()`: whether local edits or own blobs have not reached a peer yet.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Pending {
    pub unsent: bool,
    /// Hashes of blobs added here that no peer has confirmed (the shell pins them in its store).
    pub uploads: Vec<String>,
    /// Originals only this device holds (`uploads` plus a local board's originals): never evicted.
    pub pins: Vec<String>,
}

/// What `App.drop()` carries (`DropPayload` of `web/src/api.ts`), decoded from JS.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WebDrop {
    pub files: Vec<(String, Vec<u8>)>,
    /// Files prepared off-thread by the media worker and already stored in IndexedDB (`BlobStore`).
    pub prepared_files: Vec<(String, ref_core::library::PrimedMedia)>,
    pub urls: Vec<String>,
    pub html: Option<String>,
    pub text: Option<String>,
    pub at: Option<[f64; 2]>,
    pub from_paste: bool,
}

/// Result of [`prepare_media`] for the media worker (`prepareMedia` of `web/src/api.ts`).
#[derive(Clone, Debug, PartialEq)]
pub struct PreparedMedia {
    pub hash: String,
    pub mime: String,
    pub width: f64,
    pub height: f64,
    pub dhash: Option<u64>,
    /// Several frames under a still-image MIME (animated WebP).
    pub animated: bool,
}

/// Hash, type, size and perceptual hash of a media file, off the main thread and with no `Core`
/// (spec 6.5): the same functions the core runs in `library::store_blob`. `None` for bytes
/// that are not media or whose header is malformed: the worker then hands the file to the core
/// unprepared, which refuses it, so nothing is stored at an invented size.
pub fn prepare_media(bytes: &[u8]) -> Option<PreparedMedia> {
    let (mime, width, height) = ref_core::library::probe_media(bytes)?;
    Some(PreparedMedia {
        hash: blake3::hash(bytes).to_hex().to_string(),
        animated: ref_core::library::is_animated(&mime, bytes),
        mime,
        width,
        height,
        dhash: ref_core::dedup::dhash_from_bytes(bytes),
    })
}

/// Tab title when there is no board title to show (untitled board, waiting for access).
const APP_NAME: &str = "MiRef";
/// Shortest gap between two `send_now` sends: one update per 50 ms while typing or dragging.
const SEND_GAP_MS: f64 = 50.0;
const COMMENT_TAP_SLOP: f64 = 4.0;

/// Connection/access summary returned by `App.status()`, matching `web/src/api.ts`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AppStatus {
    pub state: &'static str,
    pub peers: usize,
}

#[derive(Clone, Copy)]
struct ActivePointer {
    id: i32,
    at: [f64; 2],
    button: ref_core::gesture::Button,
    comment_tap: Option<[f64; 2]>,
}

/// Target-independent core controller behind the `wasm-bindgen` `App` export.
pub struct AppCore {
    core: Core,
    scene: SceneBuilder,
    host: Rc<dyn HostPort>,
    store_state: Rc<RefCell<StoreState>>,
    guest_name: Rc<RefCell<String>>,
    node_id: String,
    auth: WebAuth,
    comments_supported: std::collections::HashMap<String, CommentCaps>,
    sync: SyncBridge,
    frames: Vec<Vec<u8>>,
    /// A camera animation (focus toggle) was running at the last frame pull.
    view_anim: bool,
    effects: Vec<ShellEffect>,
    sent: bool,
    /// The board changed since the last `send_now`: local edits may be waiting to go out.
    send_due: bool,
    /// When `send_now` last sent (epoch ms), for the `SEND_GAP_MS` limit.
    last_send_ms: f64,
    /// Board id (or `""` for an unnamed board) that has already been fitted to the viewport.
    fitted_board: Option<String>,
    last_mode_key: ModeKey,
    /// Last values sent for the core's `Fullscreen` / `KeepAwake` / `Title` effects: a nested
    /// dispatch (e.g. `Event::Open` inside a sync event) can report the same change twice.
    last_fullscreen: bool,
    last_wake_lock: bool,
    last_title: String,
    /// Board title last reported by `Effect::Title` (shown only once access is granted).
    core_title: String,
    denied: bool,
    space_down: bool,
    /// PureRef "Left MB + key" letter (V/Z/S/C/D), copied into `Pointer::held`.
    held_keys: ref_core::gesture::HeldKeys,
    active_pointer: Option<ActivePointer>,
    /// Draw mode to restore when the stylus's eraser end lifts (`#163`).
    eraser_restore: Option<ref_core::tool::DrawMode>,
    /// Active `https://` `Effect::Fetch` purposes so a browser `"network"` failure surfaces a CORS hint (`#35`).
    pending_https_fetches: std::collections::HashSet<String>,
    dropped_effects: u64,
    /// Which blobs this device serves as an editor (`Own` on touch devices, spec 6.6).
    serve_scope: ServeScope,
    /// Item whose text the hidden text area is editing (between `beginEdit` and its end).
    editing: Option<String>,
    /// The text selection `(characters, backward)` the shell's text area holds, as last sent either way.
    shell_selection: Option<(std::ops::Range<usize>, bool)>,
    /// The text value the shell's text area holds, as last sent either way.
    shell_text: Option<String>,
    /// Last hover position of a mouse or pen (for the overlay's cursor), `None` for touch.
    hover: Option<[f64; 2]>,
    /// Pending async sync startups requested during the latest dispatch (consumed by wasm `App`).
    /// Set in embed mode ([`AppCore::embed_open`]): whether the page lets this person edit.
    embed: Option<bool>,
    pending_spawns: Vec<SpawnRequest>,
    #[cfg(any(target_arch = "wasm32", test))]
    pending_clipboards: Vec<(ref_core::ops::BrowserClipboard, Option<PngRender>)>,
    #[cfg(any(target_arch = "wasm32", test))]
    pending_adjust_pick: Option<AdjustPixelRead>,
    #[cfg(any(target_arch = "wasm32", test))]
    pixel_image_cache: Option<CachedPixelImage>,
    /// One pixel blob read + decode at a time; newer requests wait in `pending_adjust_pick`.
    #[cfg(any(target_arch = "wasm32", test))]
    reading_pixel_pick: bool,
    #[cfg(target_arch = "wasm32")]
    reading_adjust_histogram: bool,
}

const WEB_SESSION: &str = "auth/web-session.json";
const GOOGLE_CERTS: &str = "auth:google-certs:";

#[derive(Default)]
struct CommentCaps {
    /// Current `share2` advertisement per connected peer node.
    peers: std::collections::HashMap<String, bool>,
    /// Latest keeper `Hello` advertisement (`Some(true)` capable, `Some(false)` legacy).
    keeper: Option<bool>,
    /// Remembered capability for offline drafting when every peer disconnects without a downgrade.
    offline_capable: bool,
}

impl CommentCaps {
    fn set_peer(&mut self, node: String, share2: bool) {
        self.peers.insert(node, share2);
        if share2 {
            self.offline_capable = true;
        } else if !self.has_live_capable() {
            self.offline_capable = false;
        }
    }

    fn remove_peer(&mut self, node: &str) {
        self.peers.remove(node);
    }

    fn set_keeper(&mut self, comments: bool) {
        self.keeper = Some(comments);
        if comments {
            self.offline_capable = true;
        } else if !self.has_live_capable() {
            self.offline_capable = false;
        }
    }

    fn clear_keeper(&mut self) {
        self.keeper = None;
    }

    fn has_live_capable(&self) -> bool {
        self.keeper == Some(true) || self.peers.values().any(|&cap| cap)
    }

    fn supported(&self) -> bool {
        if self.has_live_capable() {
            return true;
        }
        if self.keeper == Some(false) || !self.peers.is_empty() {
            return false;
        }
        self.offline_capable
    }
}

#[derive(Serialize, serde::Deserialize)]
struct WebSession {
    client_id: String,
    nonce: String,
    token: String,
    expires_ms: u64,
}

struct WebAuth {
    client_id: String,
    origin: String,
    member_link: Option<String>,
    popup_state: Option<String>,
    verifying: Option<WebSession>,
    certs_generation: u64,
    certs_request: Option<String>,
    new_state: fn() -> Option<String>,
}

impl Default for WebAuth {
    fn default() -> Self {
        Self {
            client_id: String::new(),
            origin: String::new(),
            member_link: None,
            popup_state: None,
            verifying: None,
            certs_generation: 0,
            certs_request: None,
            new_state: input::random_auth_state,
        }
    }
}

#[cfg(any(target_arch = "wasm32", test))]
struct CachedPixelImage {
    board: String,
    asset: String,
    image: image::RgbaImage,
}

#[cfg(any(target_arch = "wasm32", test))]
struct AdjustPixelRead {
    board: String,
    /// `Some((selection, generation))` for white-balance adjust picks; `None` for canvas eyedropper / held-S probe.
    adjust: Option<(Vec<String>, u64)>,
    asset: String,
    uv: [f64; 2],
    /// `Core::pixel_sample_generation` when the read was queued: a newer sample makes it stale.
    generation: u64,
}

#[cfg(any(target_arch = "wasm32", test))]
fn load_pixels(bytes: &[u8]) -> Option<image::DynamicImage> {
    if cfg!(feature = "embed") { ref_core::embed::decode(bytes) } else { ref_pur::probe::load(bytes).ok() }
}

#[cfg(any(target_arch = "wasm32", test))]
fn sample_rgba_image(image: &image::RgbaImage, uv: [f64; 2]) -> Option<[u8; 4]> {
    let w = image.width();
    let h = image.height();
    if w == 0 || h == 0 {
        return None;
    }
    let x = ((uv[0].clamp(0.0, 1.0) * f64::from(w)) as u32).min(w - 1);
    let y = ((uv[1].clamp(0.0, 1.0) * f64::from(h)) as u32).min(h - 1);
    Some(image.get_pixel(x, y).0)
}

/// One `ref_sync::start_web` the wasm layer must spawn: `(boot_gen, relay_url, user, serve)`.
pub type SpawnRequest = (u64, String, ref_sync::UserInfo, bool);

impl AppCore {
    pub fn new(host: Rc<dyn HostPort>, opts: ParsedStartOptions) -> Self {
        let store_state = Rc::new(RefCell::new(StoreState::from_seed(opts.files)));
        let guest_name = Rc::new(RefCell::new("Guest".to_owned()));
        let device = WebDevice::new(opts.node_key, host.clone(), guest_name.clone());
        let node_id = device.node_id_str().to_owned();
        let digest = blake3::hash(node_id.as_bytes());
        let seed_bytes: [u8; 8] = digest.as_bytes()[..8].try_into().unwrap_or([1; 8]);
        let seed = u64::from_le_bytes(seed_bytes) | 1;

        let mut core = Core::new(Box::new(MemStore::new(store_state.clone(), host.clone())), seed);
        core.set_capabilities(Capabilities::viewer());
        core.set_platform(opts.platform);
        core.set_system_locales(opts.locales);
        core.set_device(Box::new(device));
        if let Some(limits) = opts.limits {
            core.set_media_limits(limits);
        }

        let last_mode_key = mode_key(&core);
        Self {
            core,
            // Spec 6.3: a move of many items sends transforms only.
            scene: SceneBuilder::new([0., 0.], 1.).with_light_moves(true),
            host,
            store_state,
            guest_name,
            node_id,
            auth: WebAuth::default(),
            comments_supported: Default::default(),
            sync: SyncBridge::new(opts.node_key),
            frames: Vec::new(),
            view_anim: false,
            effects: Vec::new(),
            sent: false,
            send_due: false,
            last_send_ms: f64::NEG_INFINITY,
            fitted_board: None,
            last_mode_key,
            last_fullscreen: false,
            last_wake_lock: false,
            last_title: String::new(),
            core_title: String::new(),
            denied: false,
            space_down: false,
            held_keys: Default::default(),
            active_pointer: None,
            eraser_restore: None,
            pending_https_fetches: Default::default(),
            dropped_effects: 0,
            serve_scope: if opts.touch { ServeScope::Own } else { ServeScope::All },
            editing: None,
            shell_selection: None,
            shell_text: None,
            hover: None,
            pending_spawns: Vec::new(),
            embed: None,
            #[cfg(any(target_arch = "wasm32", test))]
            pending_clipboards: Vec::new(),
            #[cfg(any(target_arch = "wasm32", test))]
            pending_adjust_pick: None,
            #[cfg(any(target_arch = "wasm32", test))]
            pixel_image_cache: None,
            #[cfg(any(target_arch = "wasm32", test))]
            reading_pixel_pick: false,
            #[cfg(target_arch = "wasm32")]
            reading_adjust_histogram: false,
        }
    }

    /// Skip animations when the OS prefers reduced motion.
    pub fn set_reduced_motion(&mut self, on: bool) {
        if self.core.set_reduced_motion(on) {
            self.view_anim = false;
            if self.sent {
                self.send_view();
            }
            self.host.wake();
        }
    }

    /// Declare whether the host has a hover-capable pointer (`false` on hoverless touch tablets/phones).
    pub fn set_hover_capable(&mut self, hover: bool) {
        self.core.set_hover_capable(hover);
    }

    /// Dev/e2e-only local editable board fixture (two ungrouped images) so browser tests for local
    /// canvas and toolbar behaviour do not need a live host or relay.
    #[cfg(any(feature = "dev-links", test))]
    pub fn open_local_fixture(&mut self, board_id: &str, hashes: &[String]) {
        self.core.set_capabilities(Capabilities::web_editor());
        for hash in hashes {
            let _ = self.host.blob_has(board_id, hash);
        }
        let make_image = |id: &str, x: f64, y: f64, w: f64, h: f64, asset: Option<String>| {
            let mut node = ref_core::tool::place(ref_core::tool::Tool::Rectangle, [x, y], 1., 0)
                .expect("rectangle template");
            node.id = id.to_owned();
            node.kind = ref_editor::Kind::Image;
            (node.x, node.y, node.width, node.height) = (x, y, w, h);
            node.asset = asset;
            node
        };
        let a = make_image("img-a", 120., 120., 320., 200., hashes.first().cloned());
        let b = make_image(
            "img-b",
            620.,
            180.,
            260.,
            200.,
            hashes.get(1).cloned().or_else(|| hashes.first().cloned()),
        );
        let board = ref_core::doc::Board::from_items("Local Fixture", vec![a, b], 1)
            .expect("local fixture board");
        self.fitted_board = None;
        self.sent = false;
        self.dispatch_event(Event::Open(board));
        self.host.wake();
    }

    /// Open the items of a page that embeds MiRef: no link, no sync, no library. `can_edit` false shows them only.
    pub fn embed_open(&mut self, payload: &str, can_edit: bool) -> Result<(), String> {
        self.embed = Some(can_edit);
        self.core.set_capabilities(Capabilities::embed_editor());
        let effects = ref_core::embed::open(&mut self.core, payload).map_err(|e| e.to_string());
        if !can_edit {
            self.core.set_capabilities(Capabilities::viewer());
        }
        self.fitted_board = None;
        self.sent = false;
        self.apply_effects(effects?, false);
        self.host.wake();
        Ok(())
    }

    /// Insert items, selected, as one undo step.
    pub fn embed_insert(&mut self, payload: &str, place: ref_core::embed::Place) -> Result<(), String> {
        let effects = ref_core::embed::insert(&mut self.core, payload, place).map_err(|e| e.to_string())?;
        self.apply_effects(effects, false);
        self.host.wake();
        Ok(())
    }

    /// Set a preference of the embedded board for this visit (theme, language, grid).
    pub fn embed_set(&mut self, key: &str, value: &str) {
        let value = match value {
            "true" | "false" => ref_core::settings::Value::Bool(value == "true"),
            _ => ref_core::settings::Value::Text(value.to_owned()),
        };
        self.dispatch_event(Event::Set(key.to_owned(), value));
        self.host.wake();
    }

    /// Change fields of items (`[{"id","fields"}]`) and delete items (`[{"id","delete":true}]`) as one undo step.
    pub fn embed_patch(&mut self, changes: &str) -> Result<(), String> {
        let effects = ref_core::embed::patch(&mut self.core, changes).map_err(|e| e.to_string())?;
        self.apply_effects(effects, false);
        self.host.wake();
        Ok(())
    }

    pub fn open_link(&mut self, href: &str, guest_name: &str) {
        self.auth.member_link = ref_core::sync::parse_board_link(href).ok()
            .filter(|link| link.grant.is_none() && link.peer.is_some())
            .map(|_| href.to_owned());
        let clean_name = guest_name.trim();
        *self.guest_name.borrow_mut() = if clean_name.is_empty() {
            "Guest".to_owned()
        } else {
            clean_name.to_owned()
        };
        if !clean_name.is_empty()
            && !clean_name.eq_ignore_ascii_case("guest")
            && !ref_core::identity::is_self_alias(clean_name)
        {
            let clipped: String = clean_name.chars().take(40).collect();
            self.dispatch_event(Event::Set(
                "displayName".into(),
                ref_core::settings::Value::Text(clipped),
            ));
        }
        self.denied = false;
        if ref_core::sync::is_boards_page(href) {
            let effects = self.core.show_shared_boards();
            self.apply_effects(effects, false);
        } else {
            self.dispatch_event(Event::OpenLink(href.to_owned()));
        }
        if !ref_core::identity::author_id(&self.core).starts_with("google:") {
            let nonce = ref_core::access::identity_nonce(&self.node_id);
            if let Some(session) = self.cached_auth(&nonce) {
                self.verify_auth(session);
            }
        }
    }

    #[cfg(any(target_arch = "wasm32", test))]
    fn configure_auth(&mut self, client_id: String, origin: String) {
        self.auth.client_id = client_id;
        self.auth.origin = origin;
        self.apply_effects(vec![Effect::Auth(auth::Out::Status)], false);
    }

    fn session_store(&self) -> MemStore {
        MemStore::new(self.store_state.clone(), self.host.clone())
    }

    fn cached_auth(&self, nonce: &str) -> Option<WebSession> {
        let session: WebSession = serde_json::from_slice(&self.session_store().read(WEB_SESSION)?).ok()?;
        let now_ms = self.host.now_ms();
        (!self.auth.client_id.is_empty()
            && session.client_id == self.auth.client_id
            && session.nonce == nonce
            && session.expires_ms > now_ms.saturating_add(60_000)).then_some(session)
    }

    fn verify_auth(&mut self, session: WebSession) {
        let incoming = auth::In::Token { nonce: session.nonce.clone(), token: session.token.clone() };
        self.auth.verifying = Some(session);
        let effects = self.dispatch_auth(incoming);
        self.apply_effects(effects, false);
    }

    fn dispatch_auth(&mut self, incoming: auth::In) -> Vec<Effect> {
        let verification = matches!(incoming, auth::In::Token { .. } | auth::In::Certs(_) | auth::In::Failed(_));
        let mut effects = self.dispatch_raw(Event::Auth(incoming));
        if verification {
            if effects.iter().any(|effect| matches!(effect, Effect::Error(_))) {
                if let Some(rejected) = self.auth.verifying.take()
                    && self.cached_auth(&rejected.nonce).is_some_and(|cached| cached.token == rejected.token)
                {
                    let _ = self.session_store().remove(WEB_SESSION);
                }
                effects.extend(self.rearm_member_link());
            } else if effects.iter().any(|effect| matches!(effect, Effect::View))
                && !effects.iter().any(|effect| matches!(effect, Effect::Auth(auth::Out::FetchCerts)))
                && ref_core::identity::author_id(&self.core).starts_with("google:")
                && let Some(session) = self.auth.verifying.take()
                && let Ok(bytes) = serde_json::to_vec(&session)
            {
                let _ = self.session_store().write(WEB_SESSION, &bytes);
            }
        }
        effects
    }

    // The shared Sign in action also serves desktop hosting. Restore the web invite it replaced.
    fn rearm_member_link(&mut self) -> Vec<Effect> {
        if self.core.board_id().is_none() && !ref_core::identity::author_id(&self.core).starts_with("google:")
            && let Some(link) = self.auth.member_link.clone()
        {
            return self.dispatch_raw(Event::OpenLink(link));
        }
        Vec::new()
    }

    fn auth_failure(&mut self, message: &'static str) -> Vec<Effect> {
        self.dispatch_auth(auth::In::Failed(ref_core::i18n::tr(message).into_owned()))
    }

    fn start_auth_popup(&mut self, nonce: &str, state: String) {
        let encode = input::oauth_query;
        let client = encode(&self.auth.client_id);
        let redirect = encode(&format!("{}/auth/callback.html", self.auth.origin));
        let nonce = encode(nonce);
        let url = format!("https://accounts.google.com/o/oauth2/v2/auth?client_id={client}&redirect_uri={redirect}&response_type=id_token&scope=openid%20email%20profile&nonce={nonce}&state={state}&prompt=select_account");
        self.auth.popup_state = Some(state);
        self.effects.push(ShellEffect::AuthSignIn { url });
    }

    fn auth_out(&mut self, out: auth::Out) -> Vec<Effect> {
        match out {
            auth::Out::Status => self.dispatch_auth(auth::In::Status { user: None, client_id: self.auth.client_id.clone() }),
            auth::Out::SignOut => {
                if self.auth.popup_state.take().is_some() {
                    self.effects.push(ShellEffect::AuthCancel);
                }
                self.auth.verifying = None;
                self.auth.member_link = None;
                self.auth.certs_request = None;
                let _ = self.session_store().remove(WEB_SESSION);
                Vec::new()
            }
            auth::Out::TokenQuiet { .. } => self.dispatch_auth(auth::In::NoToken),
            // No key store in a browser.
            auth::Out::AccountKey { .. } => self.dispatch_auth(auth::In::AccountKey {
                sub: String::new(),
                key: None,
                key_gen: 0,
                problem: Some(auth::StoreProblem::Unsupported),
            }),
            auth::Out::CancelSignIn => {
                self.auth.popup_state = None;
                self.auth.verifying = None;
                self.auth.certs_request = None;
                self.effects.push(ShellEffect::AuthCancel);
                self.rearm_member_link()
            }
            auth::Out::FetchCerts => {
                self.auth.certs_generation = self.auth.certs_generation.wrapping_add(1);
                let purpose = format!("{GOOGLE_CERTS}{}", self.auth.certs_generation);
                self.auth.certs_request = Some(purpose.clone());
                vec![Effect::Fetch { url: "https://www.googleapis.com/oauth2/v3/certs".into(), purpose }]
            }
            auth::Out::SignIn | auth::Out::Token { .. } => {
                if self.auth.client_id.is_empty() || self.auth.origin.is_empty() {
                    return self.auth_failure(auth::UNCONFIGURED_MSG);
                }
                let mut effects = self.rearm_member_link();
                let cached = matches!(out, auth::Out::Token { .. });
                let nonce = match out {
                    auth::Out::Token { nonce } => nonce,
                    _ => ref_core::access::identity_nonce(&self.node_id),
                };
                // A plain sign-in wants Google's answer: the core asks for it when an owner refused the cached token.
                if let Some(session) = cached.then(|| self.cached_auth(&nonce)).flatten() {
                    let incoming = auth::In::Token { nonce, token: session.token.clone() };
                    self.auth.verifying = Some(session);
                    effects.extend(self.dispatch_auth(incoming));
                } else if let Some(state) = (self.auth.new_state)() {
                    self.start_auth_popup(&nonce, state);
                } else {
                    effects.extend(self.auth_failure("Google sign-in could not open."));
                }
                effects
            }
        }
    }

    pub fn auth_callback(&mut self, hash: &str) -> bool {
        let Some(response) = self.auth.popup_state.as_deref()
            .and_then(|expected| input::auth_response(hash, expected)) else { return false; };
        self.auth.popup_state = None;
        if let Ok(token) = response
            && let Some(expires_ms) = input::auth_expiry_ms(token)
        {
            self.verify_auth(WebSession {
                client_id: self.auth.client_id.clone(),
                nonce: ref_core::access::identity_nonce(&self.node_id),
                token: token.to_owned(),
                expires_ms,
            });
        } else {
            let effects = self.auth_failure("Google sign-in did not complete.");
            self.apply_effects(effects, false);
        }
        true
    }

    pub fn auth_cancelled(&mut self) {
        if self.auth.popup_state.take().is_some() {
            let effects = self.auth_failure("The browser blocked the Google sign-in window. Allow pop-ups and try again.");
            self.apply_effects(effects, false);
        }
    }

    fn finish_certs_request(&mut self, purpose: &str, incoming: auth::In) {
        if self.auth.certs_request.as_deref() == Some(purpose) {
            self.auth.certs_request = None;
            let effects = self.dispatch_auth(incoming);
            self.apply_effects(effects, false);
        }
    }

    pub fn set_viewport(&mut self, width: f64, height: f64, dpr: f64) {
        self.set_viewport_with_visible(width, height, dpr, None);
    }

    /// Update the canvas drawing size (`width`, `height`, `dpr`) and optionally the usable/visible
    /// viewport rectangle (`[x, y, w, h]` in surface-local CSS px, e.g. the visual viewport above a
    /// phone soft keyboard) reported to the core via `Event::Viewport`.
    pub fn set_viewport_with_visible(
        &mut self,
        width: f64,
        height: f64,
        dpr: f64,
        visible: Option<[f64; 4]>,
    ) {
        if !width.is_finite() || !height.is_finite() || !dpr.is_finite() {
            return;
        }
        let w = width.max(0.0);
        let h = height.max(0.0);
        let dpr = dpr.clamp(0.5, 16.0);
        let size = [w as f32, h as f32];
        let dpr_f32 = dpr as f32;
        let changed = self.scene.size != size || self.scene.dpr != dpr_f32;
        self.scene.size = size;
        self.scene.dpr = dpr_f32;

        let area = match visible {
            Some([vx, vy, vw, vh])
                if vx.is_finite()
                    && vy.is_finite()
                    && vw.is_finite()
                    && vh.is_finite()
                    && vw > 0.0
                    && vh > 0.0 =>
            {
                [vx, vy, vw, vh]
            }
            _ => [0.0, 0.0, w.max(1.0), h.max(1.0)],
        };
        let mut effects = self.core.set_screen_density(dpr);
        effects.extend(self.dispatch_raw(Event::Viewport(area)));
        if w > 0.0 && h > 0.0 {
            let compact = compact_layout(w, h);
            if compact != self.core.compact_layout() {
                self.core.set_compact_layout(compact);
                effects.push(Effect::View);
            }
        }

        if w > 0.0 && h > 0.0 {
            if self.core.board_visible() {
                let (fitted_now, fit_effects) = self.fit_if_needed();
                effects.extend(fit_effects);
                if !self.sent || fitted_now {
                    self.send_all();
                } else if changed {
                    self.send_view();
                }
            } else if self.core.waiting_for_access() && (changed || !self.sent) {
                self.send_all();
            }
        }
        self.apply_effects(effects, false);
    }

    /// B7: drives `Event::Tick` (called ~1 Hz by the shell, never per animation frame).
    pub fn tick(&mut self, _now_ms: f64) {
        self.dispatch_event(Event::Tick);
    }

    /// Send local edits right after they happen instead of on the next 1 Hz tick (which made every edit
    /// wait 0.5 s on average). Called by the shell on the animation frame that follows a change; edits
    /// closer together than `SEND_GAP_MS` (typing, dragging) go out together. Returns how many ms to wait
    /// before calling again (0 = nothing waiting).
    pub fn send_now(&mut self, now_ms: f64) -> f64 {
        if !self.send_due {
            return 0.0;
        }
        // Clamped: a clock that jumped back never holds a send for longer than one gap.
        let wait = (SEND_GAP_MS - (now_ms - self.last_send_ms)).min(SEND_GAP_MS);
        if wait > 0.0 {
            return wait;
        }
        self.send_due = false;
        let effects = self.core.send_pending();
        if !effects.is_empty() {
            self.last_send_ms = now_ms;
            self.apply_effects(effects, false);
        }
        0.0
    }

    /// Nudge the transport to redial immediately (e.g. browser `online` / `visibilitychange`).
    pub fn reconnect(&mut self) {
        self.sync.reconnect();
        if self.sync.had_error()
            && let Some(board) = self.core.board_id().map(str::to_owned)
        {
            let effects = ref_core::sync::retry_connect(&mut self.core, &board);
            self.apply_effects(effects, false);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn pointer(
        &mut self,
        kind: &str,
        id: i32,
        x: f64,
        y: f64,
        button: i32,
        mods: u32,
        device: &str,
        clicks: u32,
    ) {
        self.pointer_with_pressure(kind, id, x, y, button, mods, device, clicks, None);
    }

    /// Pointer event carrying the shell's normalized pen/trackpad pressure (`0.0..=1.0`).
    #[allow(clippy::too_many_arguments)]
    pub fn pointer_pressure(
        &mut self,
        kind: &str,
        id: i32,
        x: f64,
        y: f64,
        button: i32,
        mods: u32,
        device: &str,
        clicks: u32,
        pressure: f64,
    ) {
        // A stylus may report 0 on first contact; keep the stroke on real pressure from there on.
        // On move/up a 0 stays `None`, so the lift keeps the last reading.
        let pressure = match (device, kind) {
            ("pen", "down") => Some(decode_pressure(pressure).unwrap_or(0.05)),
            ("pen", _) => decode_pressure(pressure),
            _ => None,
        };
        self.pointer_with_pressure(kind, id, x, y, button, mods, device, clicks, pressure);
    }

    #[allow(clippy::too_many_arguments)]
    fn pointer_with_pressure(
        &mut self,
        kind: &str,
        id: i32,
        x: f64,
        y: f64,
        button: i32,
        mods: u32,
        device: &str,
        clicks: u32,
        pressure: Option<f32>,
    ) {
        if !x.is_finite() || !y.is_finite() {
            return;
        }
        // Handle sizes and touch gestures follow the device of each pointer (spec 6.3).
        let coarse = device == "touch";
        if coarse != self.core.coarse_pointer() {
            self.core.set_coarse_pointer(coarse);
        }
        let (shift, alt, ctrl, cmd) = decode_mods(mods);
        let btn = decode_button(button);
        // The pen's eraser end erases while the Draw tool is active, then hands the mode back (`#163`).
        let eraser = is_pen_eraser(device, button);
        if eraser && kind == "down" && self.core.tool() == ref_core::tool::Tool::Draw {
            let mode = self.core.draw_mode();
            if mode != ref_core::tool::DrawMode::Eraser {
                self.eraser_restore = Some(mode);
                self.dispatch_event(Event::Run(Action::DrawMode(ref_core::tool::DrawMode::Eraser)));
            }
        }
        let space = self.space_down;
        let held = self.held_keys.get();
        let pointer = |at: [f64; 2], button| Pointer {
            at,
            button,
            shift,
            alt,
            cmd,
            ctrl,
            clicks,
            space,
            held,
            pressure,
        };
        match kind {
            "down" => {
                let caps = self.core.capabilities();
                let comment_tap = (!caps.edit && caps.comments && self.core.board_visible()
                    && self.core.tool() == ref_core::tool::Tool::Select && self.core.modes().slideshow.is_none()
                    && btn == ref_core::gesture::Button::Left
                    && clicks == 1 && !(space || shift || alt || ctrl || cmd)).then_some([x, y]);
                self.active_pointer = Some(ActivePointer { id, at: [x, y], button: btn, comment_tap });
                self.hover = (!coarse).then_some([x, y]);
                self.dispatch_event(Event::PointerDown(pointer([x, y], btn)));
            }
            "move" => {
                if let Some(active) = &mut self.active_pointer
                    && active.id == id
                {
                    active.at = [x, y];
                    if active.comment_tap.is_some_and(|[sx, sy]| (x - sx).hypot(y - sy) > COMMENT_TAP_SLOP) {
                        active.comment_tap = None;
                    }
                }
                self.hover = (!coarse).then_some([x, y]);
                self.dispatch_event(Event::PointerMove(pointer([x, y], btn)));
            }
            "up" => {
                let mut effects = Vec::new();
                if self.active_pointer.is_some_and(|a| a.id == id) {
                    if let Some([sx, sy]) = self.active_pointer.take().and_then(|active| active.comment_tap)
                        && self.core.board_visible() && self.core.capabilities().comments
                        && (x - sx).hypot(y - sy) <= COMMENT_TAP_SLOP
                    {
                        let selection = input::comment_selection(&self.core, [x, y]);
                        effects = self.core.restore_selection(selection);
                    }
                }
                // The held letter outlives the drag: only its key-up, blur or cancel clears it.
                effects.extend(self.dispatch_raw(Event::PointerUp(pointer([x, y], btn))));
                self.apply_effects(effects, false);
                self.restore_eraser_mode();
            }
            // A still touch past the hold time (spec 6.8): the core decides what it means.
            "hold" => {
                let (at, hold_btn) = match &mut self.active_pointer {
                    Some(a) if a.id == id => {
                        a.comment_tap = None;
                        (a.at, a.button)
                    }
                    _ => ([x, y], btn),
                };
                self.dispatch_event(Event::PointerHold(pointer(at, hold_btn)));
            }
            // Lost capture, `pointercancel`, a second finger, window blur: the core reverts the
            // gesture's preview and commits nothing.
            "cancel" => {
                self.active_pointer = None;
                // Window blur, lost capture: a key-up may never arrive, so drop the held letter and Space.
                self.held_keys.clear();
                self.space_down = false;
                self.dispatch_event(Event::PointerCancel);
                self.restore_eraser_mode();
            }
            _ => {}
        }
    }

    fn restore_eraser_mode(&mut self) {
        if let Some(mode) = self.eraser_restore.take() {
            self.dispatch_event(Event::Run(Action::DrawMode(mode)));
        }
    }

    pub fn wheel(&mut self, x: f64, y: f64, dx: f64, dy: f64, mods: u32) {
        self.wheel_detected(x, y, dx, dy, mods, false);
    }

    /// Wheel with the shell's trackpad detection (`precise`: pixel-mode, fractional or two-axis deltas).
    /// The core then applies the `trackpadGestures` setting (`auto` keeps this reading, `#137`).
    pub fn wheel_detected(&mut self, x: f64, y: f64, dx: f64, dy: f64, mods: u32, precise: bool) {
        if !x.is_finite() || !y.is_finite() || !dx.is_finite() || !dy.is_finite() {
            return;
        }
        let (shift, alt, ctrl, _cmd) = decode_mods(mods);
        let wheel = Wheel { at: [x, y], dx, dy, ctrl, shift, alt, lines: false, precise };
        self.dispatch_event(Event::Wheel(wheel));
    }

    /// B3: two-finger pinch `(x, y, scale, dx, dy)`: the pan goes to the core as a pixel
    /// `Shift + Wheel` (which pans by `-dx, -dy`), the zoom as `Event::Pinch`. The core owns the
    /// pan rules (canvas lock, slideshow, waiting for access) and re-ranks downloads.
    pub fn pinch(&mut self, x: f64, y: f64, scale: f64, dx: f64, dy: f64) {
        if !x.is_finite() || !y.is_finite() {
            return;
        }
        let mut effects = Vec::new();
        if dx.is_finite() && dy.is_finite() && (dx != 0.0 || dy != 0.0) {
            let pan = Wheel { at: [x, y], dx: -dx, dy: -dy, ctrl: false, shift: true, alt: false, lines: false, precise: false };
            effects.extend(self.dispatch_raw(Event::Wheel(pan)));
        }
        if scale.is_finite() && scale > 0.0 && (scale - 1.0).abs() > f64::EPSILON {
            effects.extend(self.dispatch_raw(Event::Pinch {
                at: [x, y],
                delta: scale - 1.0,
                alt: false,
            }));
        }
        if !effects.is_empty() {
            self.apply_effects(effects, false);
        }
    }

    /// A frame the shell extracted for `ShellEffect::ExtractFrame`; the core copies it or places it on the board.
    pub fn frame_png(&mut self, id: &str, bytes: Vec<u8>, drag_out: bool) {
        self.dispatch_event(Event::FramePng { id: id.to_owned(), bytes, drag_out });
    }

    pub fn key(&mut self, key: &str, code: &str, mods: u32, down: bool) -> bool {
        let normalized = normalize_key(key, code);
        if normalized == "space" {
            self.space_down = down;
        }
        let (shift, alt, ctrl, cmd) = decode_mods(mods);
        if down {
            // Held letters are plain or Shift only; a chord such as Ctrl+C never starts one.
            if !(ctrl || cmd || alt) {
                self.held_keys.key_down(&normalized);
            }
        } else {
            if let Some(ch) = self.held_keys.key_up(&normalized) {
                let effects = self.dispatch_raw(Event::HeldKeyUp(ch));
                let handled = !effects.is_empty();
                if handled {
                    self.apply_effects(effects, false);
                }
                return handled;
            }
            return false;
        }
        if normalized.is_empty() {
            return false;
        }
        let chord = Chord { key: normalized, cmd, ctrl, alt, shift };
        // A drag swallows every chord: report it handled so the shell blocks the browser's own
        // action (Space scroll, F3 find, Ctrl+S save, Ctrl+P print) mid-drag.
        let swallowed = self.editing.is_none() && self.core.gesture_active();
        let effects = self.dispatch_raw(Event::Key(chord));
        let handled = !effects.is_empty();
        if handled {
            self.apply_effects(effects, false);
        }
        handled || swallowed
    }

    pub fn ui(&mut self, panel: &str, id: &str, value: UiValue) {
        let Some(panel) = Panel::from_name(panel).filter(|&p| self.shows(p)) else {
            return;
        };
        self.dispatch_event(Event::Ui(panel, id.to_owned(), value));
    }

    pub fn screen_color(&mut self, request: u32, color: Option<&str>, available: bool) {
        let event = if available {
            let rgba = color.and_then(|hex| {
                let hex = hex.strip_prefix('#')?;
                if hex.len() != 6 || !hex.is_ascii() { return None; }
                Some([
                    u8::from_str_radix(&hex[0..2], 16).ok()?,
                    u8::from_str_radix(&hex[2..4], 16).ok()?,
                    u8::from_str_radix(&hex[4..6], 16).ok()?,
                    255,
                ])
            });
            Event::ScreenColor { request, rgba }
        } else {
            Event::ScreenColorUnavailable { request }
        };
        self.dispatch_event(event);
    }

    #[cfg(any(target_arch = "wasm32", test))]
    fn finish_adjust_pick(&mut self, pick: AdjustPixelRead, bytes: &[u8]) {
        self.reading_pixel_pick = false;
        if self.core.board_id().unwrap_or("") == pick.board
            && let Some(image) = load_pixels(bytes).map(|img| img.to_rgba8())
        {
            self.pixel_image_cache = Some(CachedPixelImage {
                board: pick.board.clone(),
                asset: pick.asset.clone(),
                image,
            });
            self.apply_cached_pick(&pick);
        }
        // A newer probe queued while this read ran: answer it from the fresh cache, no second decode.
        if let Some(next) = self.pending_adjust_pick.take_if(|next| {
            self.pixel_image_cache.as_ref().is_some_and(|c| c.board == next.board && c.asset == next.asset)
        }) {
            self.apply_cached_pick(&next);
        }
    }

    /// Samples `pick` from the decoded-image cache if it is still the latest request.
    #[cfg(any(target_arch = "wasm32", test))]
    fn apply_cached_pick(&mut self, pick: &AdjustPixelRead) {
        if pick.generation != self.core.pixel_sample_generation() || self.core.board_id().unwrap_or("") != pick.board {
            return;
        }
        if let Some((selection, generation)) = &pick.adjust
            && (self.core.selection() != selection.as_slice() || self.core.adjust_pick_generation() != Some(*generation))
        {
            return;
        }
        let Some(cached) = self.pixel_image_cache.as_ref().filter(|c| c.board == pick.board && c.asset == pick.asset) else {
            return;
        };
        if let Some(rgba) = sample_rgba_image(&cached.image, pick.uv) {
            self.dispatch_event(Event::Pixel(rgba));
        }
    }

    /// A key pressed inside a panel field (Enter, Escape, Tab, arrows): the core decides. True: handled.
    pub fn ui_key(&mut self, panel: &str, id: &str, key: &str, code: &str, mods: u32, text: &str) -> bool {
        let Some(panel) = Panel::from_name(panel).filter(|&p| self.shows(p)) else {
            return false;
        };
        let normalized = normalize_key(key, code);
        if normalized.is_empty() {
            return false;
        }
        let (shift, alt, ctrl, cmd) = decode_mods(mods);
        let chord = Chord { key: normalized, cmd, ctrl, alt, shift };
        let effects = self.dispatch_raw(Event::UiKey { panel, id: id.to_owned(), chord, text: text.to_owned() });
        let handled = !effects.is_empty();
        self.apply_effects(effects, false);
        handled
    }

    /// The text area's whole value after an `input` event (also during composition).
    pub fn text_input(&mut self, value: &str) {
        let Some(id) = self.editing.clone() else { return };
        self.shell_text = Some(value.to_owned());
        self.dispatch_event(Event::Text(id, value.to_owned()));
    }

    /// The text area's selection in UTF-16 offsets of its value.
    pub fn text_selection(&mut self, start_utf16: u32, end_utf16: u32) {
        let Some(id) = self.editing.as_deref() else { return };
        let Some(text) = self.item_text(id) else { return };
        // The sink sends a backward selection anchor first (start > end).
        let backward = start_utf16 > end_utf16;
        let (a, b) = (start_utf16.min(end_utf16) as usize, start_utf16.max(end_utf16) as usize);
        let range = utf16_to_chars(&text, a)..utf16_to_chars(&text, b);
        let direction_changed = !range.is_empty() && self.core.text_selection_backward() != backward;
        if self.core.text_selection() != Some(range.clone()) || direction_changed {
            let mut primed = Vec::new();
            if !range.is_empty() {
                // The core takes the direction from where the anchor sits, so place the anchor first.
                // Its effects run with the final ones below, so the shell never sees the collapsed step.
                let anchor = if backward { range.end } else { range.start };
                primed = self.dispatch_raw(Event::TextSelection(anchor..anchor));
            }
            let mut effects = self.dispatch_raw(Event::TextSelection(range));
            primed.append(&mut effects);
            let effects = primed;
            self.shell_selection =
                self.core.text_selection().map(|r| (r, self.core.text_selection_backward()));
            self.apply_effects(effects, false);
        } else {
            self.shell_selection = Some((range, self.core.text_selection_backward()));
        }
    }

    /// A key outside composition while the text area has focus. True: the core handled it.
    pub fn text_key(&mut self, key: &str, code: &str, mods: u32) -> bool {
        if self.editing.is_none() {
            return false;
        }
        let normalized = normalize_key(key, code);
        if normalized.is_empty() {
            return false;
        }
        let (shift, alt, ctrl, cmd) = decode_mods(mods);
        let effects = self.dispatch_raw(Event::TextKey(Chord { key: normalized, cmd, ctrl, alt, shift }));
        let handled = !effects.is_empty();
        self.apply_effects(effects, false);
        handled
    }

    /// The text area lost focus: the edit ends.
    pub fn text_blur(&mut self) {
        let effects = self.end_edit_session();
        self.apply_effects(effects, false);
    }

    /// Files are dragged over the page (`true`) or left it (`false`).
    pub fn drag_files(&mut self, over: bool) {
        self.dispatch_event(Event::DragFiles(over));
    }

    /// One drop or paste; the core decides what each part is (spec 6.5).
    pub fn drop(&mut self, payload: WebDrop) {
        if !payload.prepared_files.is_empty() {
            let board = self.core.board_id().unwrap_or("").to_owned();
            let mut prepared = Vec::with_capacity(payload.prepared_files.len());
            for (name, meta) in payload.prepared_files {
                let hash = meta.hash.clone();
                self.store_state.borrow_mut().mark_own_blob(&board, &hash);
                self.core.prime_media(meta);
                prepared.push(PreparedDropFile { name, hash });
            }
            let fallback_files = payload.files.into_iter().map(|(name, bytes)| DropFile { name, bytes }).collect();
            self.dispatch_event(Event::DropPrepared(PreparedDropPayload {
                files: prepared,
                fallback_files,
                urls: payload.urls,
                html: payload.html,
                text: payload.text,
                at: payload.at,
                from_paste: payload.from_paste,
            }));
            return;
        }
        let item = DropItem {
            promised_files: Vec::new(),
            images: Vec::new(),
            local_files: payload.files.into_iter().map(|(name, bytes)| DropFile { name, bytes }).collect(),
            urls: payload.urls,
            html: payload.html.into_iter().collect(),
            text: payload.text,
            ..Default::default()
        };
        self.dispatch_event(Event::Drop(DropPayload {
            items: vec![item],
            errors: Vec::new(),
            at: payload.at,
            from_paste: payload.from_paste,
        }));
    }

    /// Bytes for a `pickFile` or `fetch` effect.
    pub fn file(&mut self, purpose: &str, name: &str, bytes: Vec<u8>) {
        self.pending_https_fetches.remove(purpose);
        if purpose.starts_with(GOOGLE_CERTS) {
            self.finish_certs_request(purpose, auth::In::Certs(bytes));
            return;
        }
        self.dispatch_event(Event::File { purpose: purpose.to_owned(), name: name.to_owned(), bytes });
    }

    /// A `fetch` reply or `replace` pick the media worker already stored in IndexedDB: only its
    /// metadata enters the core, so a large original is never copied into wasm memory.
    pub fn file_prepared(&mut self, purpose: &str, name: &str, meta: ref_core::library::PrimedMedia) {
        self.pending_https_fetches.remove(purpose);
        let board = self.core.board_id().unwrap_or("").to_owned();
        let hash = meta.hash.clone();
        self.store_state.borrow_mut().mark_own_blob(&board, &hash);
        self.core.prime_media(meta);
        self.dispatch_event(Event::FilePrepared { purpose: purpose.to_owned(), name: name.to_owned(), hash });
    }

    /// The answer to `makeSmall`: a line `<asset> <look>[ <file>]` per copy, files already in the store.
    pub fn small_made(&mut self, board: &str, made: &str) {
        let made = made.lines().filter_map(|line| {
            let mut words = line.split(' ');
            let (asset, look) = (words.next()?.to_owned(), words.next()?.to_owned());
            let file = words.next().map(str::to_owned);
            if let Some(file) = &file { self.store_state.borrow_mut().mark_own_blob(board, file); }
            Some(ref_core::small::Made { asset, look, file })
        }).collect();
        self.dispatch_event(Event::SmallMade { board: board.to_owned(), made });
    }

    /// A `pickFile` or `fetch` effect failed (or the shell's store refused the bytes).
    pub fn file_failed(&mut self, purpose: &str, message: &str) {
        let was_https = self.pending_https_fetches.remove(purpose);
        if purpose.starts_with(GOOGLE_CERTS) {
            let message = ref_core::i18n::tr("Could not load Google signing keys. Try again.").into_owned();
            self.finish_certs_request(purpose, auth::In::Failed(message));
            return;
        }
        let cors_hint;
        let message = if was_https && message.trim() == "network" && purpose.starts_with("media-url:") {
            cors_hint = ref_core::i18n::tr(
                "Couldn't fetch that URL in the browser (the site may block cross-origin CORS requests). Paste the image or open it in the MiRef desktop app.",
            );
            cors_hint.as_ref()
        } else {
            message
        };
        self.dispatch_event(Event::FileFailed { purpose: purpose.to_owned(), message: message.to_owned() });
    }

    /// `None`: the shell may read the file; else the core's message.
    pub fn accepts(&self, name: &str, size: f64) -> Option<String> {
        let size = if size.is_finite() && size > 0.0 { size as u64 } else { 0 };
        self.core.accepts_file(name, size).err()
    }

    /// The media worker's perceptual hash for a blob, before the drop or file event that adds it.
    pub fn prime_media(&mut self, hash: &str, dhash: Option<u64>) {
        self.core.prime_dhash(hash, dhash);
    }

    /// The DOM overlay list (`ref_scene::overlay`) as JSON, `None` when no board is shown.
    pub fn overlay_json(&self) -> Option<String> {
        if !self.core.board_visible() {
            return None;
        }
        let mut overlay = self.scene.overlay_with(&self.core, self.hover, self.space_down);
        if let Some(hud) = self.core.hud_view() {
            let style = self.core.canvas_style();
            let accent = self.core.accent_palette();
            let css = |token: u32| {
                let c = ref_core::theme::resolve_color_with(token, style.light_ui, &accent);
                let (r, g, b, a) = ((c >> 24) & 255, (c >> 16) & 255, (c >> 8) & 255, c & 255);
                if a == 255 {
                    format!("#{r:02x}{g:02x}{b:02x}")
                } else {
                    format!("rgba({r}, {g}, {b}, {:.3})", a as f64 / 255.0)
                }
            };
            overlay.parts.push(ref_scene::overlay::Part::Label {
                key: "pointer-hud".into(),
                at: [hud.at[0] as f32, hud.at[1] as f32],
                anchor: ref_scene::overlay::LabelAnchor::TopCenter,
                style: ref_scene::overlay::LabelStyle::Hud,
                text: hud.text,
                secondary: None,
                bg: Some(css(ref_core::theme::DRAG_HUD_BG)),
                border: Some(css(ref_core::theme::ACCENT_BORDER)),
                color: Some(css(ref_core::theme::INK_STRONG)),
                dot: hud.swatch.map(|[r, g, b]| format!("#{r:02x}{g:02x}{b:02x}")),
                opacity: 1.0,
            });
        }
        serde_json::to_string(&overlay).ok()
    }

    /// Save and send now (page hidden or closing).
    pub fn flush(&mut self) {
        let effects = self.core.flush();
        self.apply_effects(effects, false);
    }

    /// The page was hidden or shown again.
    pub fn set_away(&mut self, away: bool) {
        let effects = self.core.set_away(away);
        self.apply_effects(effects, false);
    }

    /// The shell's blob store lost an original an output needs (`BlobStore.readOriginal`): fetch it now.
    pub fn request_blob(&mut self, board: &str, hash: &str) {
        let effects = self.core.request_blob(board, hash);
        self.apply_effects(effects, false);
    }

    pub fn pending(&self) -> Pending {
        Pending {
            unsent: self.core.unsent_changes(),
            uploads: self.core.pending_uploads(),
            pins: self.core.unreplicated_blobs(),
        }
    }

    /// Item being edited in the hidden text area, if any.
    pub fn editing(&self) -> Option<&str> {
        self.editing.as_deref()
    }

    /// The core behind the glue (read-only, for tests and diagnostics).
    pub fn core(&self) -> &Core {
        &self.core
    }

    pub fn take_frames(&mut self) -> Vec<Vec<u8>> {
        // The focus animation moves the camera with the clock, not with input: redraw the view each
        // frame while it runs, plus once more when it settles, and ask for the next frame.
        let animating = self.core.camera_animating();
        if (animating || self.view_anim) && self.sent {
            self.send_view();
        }
        if animating {
            self.host.wake();
        }
        self.view_anim = animating;
        std::mem::take(&mut self.frames)
    }

    /// Whether this shell draws `panel`: the editor panels for an editor, else only the step-1 viewer panels
    /// (spec 6.2, 6.3). The core also builds panels the web has no use for (library, versions, gallery).
    fn shows(&self, panel: Panel) -> bool {
        // The embedding page has its own title, save, share and menus.
        if self.embed.is_some() && EMBED_HIDDEN.contains(&panel) {
            return false;
        }
        if self.core.capabilities().edit {
            EDITOR_PANELS.contains(&panel)
        } else {
            VIEWER_PANELS.contains(&panel)
        }
    }

    pub fn panels(&self) -> Vec<&'static str> {
        Panel::NAMES
            .iter()
            .filter(|&&(panel, _)| self.shows(panel))
            .filter_map(|&(panel, name)| self.core.panel(panel).map(|_| name))
            .collect()
    }

    pub fn panel_json(&self, name: &str) -> Option<String> {
        let panel = Panel::from_name(name).filter(|&p| self.shows(p))?;
        let node = self.core.panel(panel)?;
        serde_json::to_string(&node).ok()
    }

    pub fn take_effects(&mut self) -> Vec<ShellEffect> {
        std::mem::take(&mut self.effects)
    }

    fn queue_rich_clipboard(&mut self, text: String, render: Option<PngRender>) {
        #[cfg(any(target_arch = "wasm32", test))]
        if let Some(request) = ref_core::ops::BrowserClipboard::from_copy(&self.core, &text) {
            self.pending_clipboards.push((request, render));
            return;
        }
        self.effects.push(ShellEffect::CopyRich { text, render });
    }

    pub fn theme_css(&self) -> String {
        theme_css::theme_css(&self.core)
    }

    /// Whether the `sharpText` setting (field-rendered canvas text) is on.
    pub fn sharp_text(&self) -> bool {
        self.core.sharp_text()
    }

    /// Whether UI chrome stays pinned open (`uiPinned` setting, always true on compact layouts).
    pub fn chrome_pinned(&self) -> bool {
        self.core.chrome_pinned()
    }

    /// Accessible names the shell's widgets need but no panel node carries (close and dismiss buttons, stepper
    /// arrows, slide dots), translated by the core. `slideOf` keeps its `{current}` and `{total}` placeholders.
    pub fn labels(&self) -> Vec<(&'static str, String)> {
        use ref_core::i18n::tr;
        vec![
            ("close", tr("Close").into_owned()),
            ("dismiss", tr("Dismiss").into_owned()),
            ("decrease", tr("Decrease").into_owned()),
            ("increase", tr("Increase").into_owned()),
            ("slideOf", tr("{current} of {total}").into_owned()),
            ("textEditor", tr("Edit text").into_owned()),
            ("hue", tr(ref_core::ui::HUE_SLIDER_LABEL).into_owned()),
            ("shade", tr(ref_core::ui::SHADE_AREA_LABEL).into_owned()),
            ("tools", tr("Tools").into_owned()),
            ("noFill", tr("No fill").into_owned()),
            // Channel letters as the desktop colour picker draws them (`ref_core::ui::RGB_CHANNELS`).
            ("rgbR", ref_core::ui::RGB_CHANNELS[0].to_owned()),
            ("rgbG", ref_core::ui::RGB_CHANNELS[1].to_owned()),
            ("rgbB", ref_core::ui::RGB_CHANNELS[2].to_owned()),
            ("editText", tr("Edit text").into_owned()),
            ("appMenu", tr("App menu").into_owned()),
        ]
    }

    pub fn blob_ready(&mut self, board: &str, hash: &str) {
        if board.is_empty() || !ref_core::library::valid_blob_hash(hash) {
            return;
        }
        // `Host.blobHas` is the source of truth (its index is updated before `blobReady`, and
        // eviction removes entries), so the download's landed mark is dropped here (mf8 review).
        self.store_state.borrow_mut().blob_committed(board, hash);
        self.dispatch_event(Event::Net(net::In::BlobReady {
            board: board.to_owned(),
            hash: hash.to_owned(),
        }));
    }

    /// The `<video>` pool / GIF player reports playback (feeds the Player panel's time line).
    pub fn media_progress(&mut self, id: &str, playing: bool, time: f64, duration: f64) {
        if id.is_empty() || !time.is_finite() || !duration.is_finite() {
            return;
        }
        self.dispatch_event(Event::MediaProgress { id: id.to_owned(), playing, time, duration });
    }

    pub fn status(&self) -> AppStatus {
        let peers = self.sync.peer_count(self.core.board_id());
        let state = if self.denied {
            "denied"
        } else if self.core.waiting_for_access() {
            "waiting"
        } else if self.sync.is_starting() {
            "connecting"
        } else if self.core.board_visible() {
            if self.sync.is_running() && peers > 0 {
                "live"
            } else {
                "offline"
            }
        } else if self.sync.is_running() {
            "connecting"
        } else if self.sync.had_error() {
            "offline"
        } else {
            "idle"
        };
        AppStatus { state, peers }
    }

    pub fn dropped_effects(&self) -> u64 {
        self.dropped_effects
    }

    pub fn sync_bridge(&self) -> &SyncBridge {
        &self.sync
    }

    pub fn drain_pending_spawns(&mut self) -> Vec<SpawnRequest> {
        std::mem::take(&mut self.pending_spawns)
    }

    pub fn store_state(&self) -> Rc<RefCell<StoreState>> {
        self.store_state.clone()
    }

    pub fn host(&self) -> Rc<dyn HostPort> {
        self.host.clone()
    }

    pub fn node_key(&self) -> [u8; 32] {
        self.sync.node_key()
    }

    /// Process a `ref_sync::SyncEvent` arriving asynchronously on wasm32.
    pub fn on_sync_event(&mut self, event: ref_sync::SyncEvent) {
        let peers_before = self.sync.peer_count(self.core.board_id());
        match &event {
            ref_sync::SyncEvent::PeerUp { board, node, .. } => self.sync.note_peer_up(board, node),
            ref_sync::SyncEvent::PeerDown { board, node } => self.sync.note_peer_down(board, node),
            #[cfg(debug_assertions)]
            ref_sync::SyncEvent::PeerPath { board, node, path } => self.sync.note_peer_path(board, node, *path),
            _ => {}
        }
        let peers_changed = self.sync.peer_count(self.core.board_id()) != peers_before;
        let Some(mapped) = sync_bridge::map_sync_event(event) else {
            if peers_changed {
                self.host.wake();
            }
            return;
        };
        self.dispatch_event(Event::Net(mapped));
        if peers_changed {
            self.host.wake();
        }
    }

    fn apply_net_event(&mut self, input: net::In) {
        match &input {
            net::In::PeerCaps { board, node, share2 } => {
                self.comments_supported.entry(board.clone()).or_default().set_peer(node.clone(), *share2);
            }
            net::In::PeerDown { board, node } => {
                if let Some(caps) = self.comments_supported.get_mut(board) {
                    caps.remove_peer(node);
                }
            }
            net::In::KeeperDown { board } => {
                if let Some(caps) = self.comments_supported.get_mut(board) {
                    caps.clear_keeper();
                }
            }
            // Hello is variant zero in the frozen keeper wire format. Only decode that small frame here.
            net::In::KeeperFrame { board, bytes } if bytes.first() == Some(&0) => {
                if let Ok(ref_keep::wire::FromKeeper::Hello { caps, .. }) = ref_keep::wire::decode(bytes) {
                    let supported = caps.contains(&ref_keep::cap_keep_comments());
                    self.comments_supported.entry(board.clone()).or_default().set_keeper(supported);
                }
            }
            _ => {}
        }
        let is_access = matches!(input, net::In::Access { .. });
        let role = role_input(&input);
        let arrived = match &input {
            net::In::BlobReady { hash, .. } => Some(hash.clone()),
            _ => None,
        };
        let mut effects = self.dispatch_raw(Event::Net(input));
        if let Some(hash) = arrived {
            // One picture came: redraw the items that show it, not the whole board (every other picture would be
            // set up again, once per file, for as long as the board loads).
            for effect in &mut effects {
                if matches!(effect, Effect::BoardChanged) {
                    *effect = Effect::Items { changed: self.core.items_showing(&hash), deleted: Vec::new() };
                }
            }
        }
        self.apply_effects_with(effects, is_access, role);
    }

    #[cfg(target_arch = "wasm32")]
    pub fn on_sync_boot_ready(
        &mut self,
        boot_gen: u64,
        handle: crate::sync_bridge::SyncHandle,
        user: ref_sync::UserInfo,
        relay_url: String,
    ) -> bool {
        let Some((board, node, ticket)) = self.sync.on_boot_ready(boot_gen, handle, user, relay_url) else {
            return false;
        };
        self.dispatch_event(Event::Net(net::In::Started { board, node, ticket }));
        true
    }

    pub fn on_sync_boot_or_stream_failed(&mut self, boot_gen: u64, message: String) {
        if self.sync.on_boot_or_stream_failed(boot_gen) {
            self.dispatch_event(Event::Net(net::In::Error(message)));
        }
    }

    // ------------------------------------------------------------ internal loop

    fn dispatch_raw(&mut self, event: Event) -> Vec<Effect> {
        let state = self.core.ui_state(false, self.editing.is_some());
        self.core.dispatch(event, &state)
    }

    /// Text of an unlocked item (the text area's value while it is edited).
    fn item_text(&self, id: &str) -> Option<String> {
        self.core.edit_text(id)
    }

    /// Set the capabilities, the panels, writing and serving from this device's role on the open board
    /// (spec 6.1, 6.2). Called after a dispatch that handled an access message or opened a board.
    /// Returns the effects of ending a text edit when the device lost write access.
    fn update_role(&mut self) -> (bool, Vec<Effect>) {
        if self.embed.is_some() {
            return (false, Vec::new()); // the embedding page decides, no board record does
        }
        let mut caps = Capabilities::viewer();
        if let Some(board) = self.core.board_id() {
            let link_role = ref_core::keep::link_role(&self.core, board);
            let editor = ref_core::access::can_write(&self.core, board, &self.node_id)
                || link_role == Some(ref_core::access::Role::Editor);
            let commenter = !editor && (ref_core::access::can_comment(&self.core, board, &self.node_id)
                || link_role == Some(ref_core::access::Role::Commenter));
            if editor || commenter {
                caps = if editor { Capabilities::web_editor() } else { Capabilities::web_commenter() };
                caps.comments = self.comments_supported.get(board).is_some_and(CommentCaps::supported);
            } else {
                let has_comments = |id| ref_core::panels::comments::effective_thread(&self.core, id)
                    .is_some_and(|thread| !thread.entries.is_empty());
                caps.comments = has_comments(ref_core::comments_doc::BOARD_TARGET)
                    || self.core.board().is_some_and(|doc| doc.items().iter().any(|item| has_comments(&item.id)));
            }
        }
        let editor = caps.edit;
        let changed = self.core.capabilities() != caps;
        if changed {
            self.core.set_capabilities(caps);
            if !editor {
                self.scene.marquee = None;
                self.active_pointer = None;
            }
        }
        let changed = self.sync.set_can_write(editor) || changed;
        let effects = if editor { Vec::new() } else { self.end_edit_session() };
        (changed, effects)
    }

    /// `Effect::BeginEdit`: the core starts editing an item's text (desktop `begin_edit`, one undo step).
    fn begin_edit(&mut self, id: String) -> Vec<Effect> {
        let prior = (self.editing.is_none() || self.editing.as_deref() == Some(id.as_str()))
            .then(|| self.core.text_selection())
            .flatten();
        let mut effects = self.end_edit_session();
        if let Some(range) = prior {
            effects.extend(self.dispatch_raw(Event::TextSelection(range)));
        }
        let Some(text) = self.item_text(&id) else {
            return effects;
        };
        let chars = self.core.initial_edit_selection(&id);
        self.editing = Some(id.clone());
        effects.extend(self.dispatch_raw(Event::TextStart));
        effects.extend(self.dispatch_raw(Event::TextSelection(chars.clone())));
        let backward = self.core.text_selection_backward();
        self.shell_selection = Some((chars.clone(), backward));
        self.shell_text = Some(text.clone());
        let lo = chars_to_utf16(&text, chars.start);
        let hi = chars_to_utf16(&text, chars.end);
        let (sel_start, sel_end) = if backward { (hi, lo) } else { (lo, hi) };
        self.effects.push(ShellEffect::BeginEdit {
            id,
            sel_start,
            sel_end,
            text,
        });
        effects
    }

    /// End the current text edit in the core (`Event::TextEnd`), if one is open.
    fn end_edit_session(&mut self) -> Vec<Effect> {
        let Some(id) = self.editing.take() else {
            return Vec::new();
        };
        self.shell_selection = None;
        self.shell_text = None;
        self.effects.push(ShellEffect::EndEdit);
        let mut effects = self.dispatch_raw(Event::TextEnd);
        // The last keystrokes may be behind an in-flight append. Give the keeper transport time to
        // send them while the page is still active, before a close can tear down its connection.
        if self.sync.peer_count(self.core.board_id()) == 0 && !ref_core::sync::read_only(&self.core) {
            effects.extend(ref_core::keep::flush(&mut self.core));
        }
        if self.core.board().and_then(|b| b.get(&id)).is_some() {
            effects.push(Effect::Items { changed: vec![id], deleted: Vec::new() });
        }
        effects
    }

    fn dispatch_event(&mut self, event: Event) {
        match event {
            Event::Net(input) => self.apply_net_event(input),
            event => {
                let effects = self.dispatch_raw(event);
                self.apply_effects(effects, false);
            }
        }
    }

    fn current_board_key(&self) -> Option<String> {
        self.core
            .board_visible()
            .then(|| self.core.board_id().unwrap_or("").to_owned())
    }

    /// Fit a newly shown board once. Returns whether it fitted and the core's effects of `FitAll`
    /// (`PrioritizeBlobs` for the new view, shell effects), which the caller must apply.
    fn fit_if_needed(&mut self) -> (bool, Vec<Effect>) {
        let Some(key) = self.current_board_key() else {
            return (false, Vec::new());
        };
        if self.fitted_board.as_deref() == Some(key.as_str()) {
            return (false, Vec::new());
        }
        if self.scene.size[0] <= 0.0 || self.scene.size[1] <= 0.0 {
            return (false, Vec::new());
        }
        let mut effects = self.dispatch_raw(Event::Run(Action::FitAll));
        // The caller sends a full frame with the fitted camera right after this.
        effects.retain(|e| !matches!(e, Effect::View));
        self.fitted_board = Some(key);
        (true, effects)
    }

    fn handle_net_out(&mut self, out: net::Out) -> Option<Event> {
        let out = match out {
            // A phone serves only the blobs it added (spec 6.6); the core announces every blob it holds.
            net::Out::HaveBlobs { board, mut hashes } if self.serve_scope == ServeScope::Own => {
                let pending =
                    if self.core.board_id() == Some(board.as_str()) { self.core.pending_uploads() } else { Vec::new() };
                let store = self.store_state.borrow();
                hashes.retain(|h| store.is_own_blob(&board, h) || pending.contains(h));
                drop(store);
                if hashes.is_empty() {
                    return None;
                }
                net::Out::HaveBlobs { board, hashes }
            }
            other => other,
        };
        match self.sync.run_net(out) {
            NetAction::None => None,
            NetAction::ImmediateStarted { board, node, ticket } => {
                Some(Event::Net(net::In::Started { board, node, ticket }))
            }
            NetAction::SpawnWeb { boot_gen, relay_url, user, serve } => {
                self.pending_spawns.push((boot_gen, relay_url, user, serve));
                None
            }
        }
    }

    fn map_png_request(&self, request: ref_core::PngRequest) -> Option<PngRender> {
        if !request.scale.is_finite()
            || request.scale <= 0.0
            || request.rect.iter().any(|v| !v.is_finite())
            || request.rect[2] <= 0.0
            || request.rect[3] <= 0.0
        {
            return None;
        }
        let node_ids = if request.items.is_empty() {
            Vec::new()
        } else {
            let ids: Vec<u32> = request
                .items
                .iter()
                .filter_map(|id| self.scene.node_id_for_item(id))
                .collect();
            if ids.is_empty() {
                return None;
            }
            ids
        };
        Some(PngRender { rect: request.rect, scale: request.scale, node_ids })
    }

    fn apply_effects(&mut self, initial: Vec<Effect>, from_access: bool) {
        self.apply_effects_with(initial, from_access, from_access);
    }

    /// `apply_effects`; `role` also sets the role first (an access message or a keeper input handled).
    fn apply_effects_with(&mut self, initial: Vec<Effect>, from_access: bool, role: bool) {
        // Network-only effects (the 1 Hz presence beat) change nothing on screen, so they must not wake the shell.
        let had_effects = initial.iter().any(|e| !matches!(e, Effect::Net(_)));
        let frames_before = self.frames.len();
        let effects_before = self.effects.len();
        let mut queue: VecDeque<(Effect, bool)> =
            initial.into_iter().map(|e| (e, from_access)).collect();
        let mut need_all = false;
        let mut need_view = false;
        let mut board_changed = false;
        let mut changed_ids = Vec::new();

        // The role decides what may go out in this very batch (the document, `Have`), so it is set
        // before the effects run.
        if role || queue.iter().any(|(e, _)| matches!(e, Effect::BoardChanged)) {
            let (changed, end_effects) = self.update_role();
            need_all |= changed;
            queue.extend(end_effects.into_iter().map(|e| (e, false)));
        }

        loop {
            while let Some((effect, is_access)) = queue.pop_front() {
                match effect {
                    Effect::View | Effect::Selection | Effect::SettingsChanged => {
                        // A rename or group change shows only as View; pan and zoom never send View.
                        self.send_due = true;
                        need_view = true;
                    }
                    Effect::Marquee(rect) => {
                        self.scene.marquee = rect;
                        need_view = true;
                    }
                    Effect::Items { changed, deleted } => {
                        // Items changed: maybe a local edit; `send_now` sends only if the version moved.
                        self.send_due = true;
                        self.scene.forget_extent();
                        if !deleted.is_empty() {
                            need_all = true;
                        } else {
                            changed_ids.extend(changed);
                        }
                    }
                    Effect::BoardChanged => {
                        board_changed = true;
                        #[cfg(any(target_arch = "wasm32", test))]
                        {
                            self.pixel_image_cache = None;
                        }
                    }
                    Effect::ReleaseImageCache => {
                        #[cfg(any(target_arch = "wasm32", test))]
                        {
                            self.pixel_image_cache = None;
                        }
                    }
                    Effect::OpenUrl(url) => {
                        self.effects.push(ShellEffect::OpenUrl { url });
                    }
                    Effect::Copy(text) => {
                        self.effects.push(ShellEffect::Copy { text });
                    }
                    Effect::CopyRich { text, render } => {
                        let render = render.and_then(|request| self.map_png_request(request));
                        if !text.is_empty() || render.is_some() {
                            self.queue_rich_clipboard(text, render);
                        }
                    }
                    Effect::CopyImage { bytes, .. } => {
                        self.effects.push(ShellEffect::CopyImage { png: bytes });
                    }
                    Effect::ImageOutputs { target, text, items, fallback } => {
                        let fallback = fallback.and_then(|request| self.map_png_request(request));
                        self.effects.push(ShellEffect::ImageOutputs {
                            clipboard: target == ref_core::export::OutputTarget::Clipboard,
                            text,
                            items: items.into_iter().map(WebImageOutput::from).collect(),
                            fallback,
                        });
                    }
                    Effect::RenderPng { name, rect, scale, items } => {
                        if let Some(render) = self.map_png_request(ref_core::PngRequest { rect, scale, items }) {
                            self.effects.push(ShellEffect::RenderPng { name, render });
                        }
                    }
                    Effect::SaveFile { name, bytes } => {
                        self.effects.push(ShellEffect::Download { name, bytes });
                    }
                    Effect::SaveFileAs { name, bytes } => {
                        self.effects.push(ShellEffect::DownloadAs {
                            name,
                            bytes,
                            prompt: ref_core::i18n::tr("Save As…").into_owned(),
                        });
                    }
                    Effect::SaveFiles { files, .. } => {
                        self.effects.push(ShellEffect::DownloadFiles { files });
                    }
                    // Browsers cannot write OS file lists to the clipboard (#113): fall back to copying a PNG or downloading.
                    Effect::CopyFiles(mut files) => {
                        if files.len() == 1 && files[0].1.starts_with(b"\x89PNG\r\n\x1a\n") {
                            self.effects.push(ShellEffect::CopyImage { png: files.remove(0).1 });
                        } else if !files.is_empty() {
                            self.effects.push(ShellEffect::DownloadFiles { files });
                        }
                    }
                    Effect::BeginEdit(id) => {
                        changed_ids.push(id.clone());
                        for next in self.begin_edit(id) {
                            queue.push_back((next, false));
                        }
                    }
                    Effect::EndEdit => {
                        for next in self.end_edit_session() {
                            queue.push_back((next, false));
                        }
                    }
                    Effect::FocusUi(id) => {
                        self.effects.push(ShellEffect::FocusUi { id });
                    }
                    Effect::PickScreenColor { request } => {
                        self.effects.push(ShellEffect::PickScreenColor { request });
                    }
                    #[cfg(any(target_arch = "wasm32", test))]
                    Effect::PickPixel { asset, uv } => {
                        let generation = self.core.pixel_sample_generation();
                        let adjust = self.core.adjust_pick_generation().map(|generation| (self.core.selection().to_vec(), generation));
                        let board = if adjust.is_some() {
                            let Some(board) = self.core.board_id() else { continue };
                            board.to_owned()
                        } else {
                            self.core.board_id().unwrap_or("").to_owned()
                        };
                        if let Some(cached) = &self.pixel_image_cache
                            && cached.board == board
                            && cached.asset == asset
                        {
                            if let Some(rgba) = sample_rgba_image(&cached.image, uv) {
                                for next in self.dispatch_raw(Event::Pixel(rgba)) {
                                    queue.push_back((next, false));
                                }
                            }
                        } else {
                            // Replaces an older queued request: only the latest sample matters.
                            self.pending_adjust_pick = Some(AdjustPixelRead { board, adjust, asset, uv, generation });
                        }
                    }
                    Effect::PickFile { purpose, extensions } => {
                        let multiple = purpose == "add-media";
                        self.effects.push(ShellEffect::PickFile { purpose, extensions, multiple });
                    }
                    Effect::MakeSmall(job) => {
                        self.effects.push(ShellEffect::MakeSmall { board: job.board, assets: job.assets });
                    }
                    Effect::ReadClipboard => {
                        self.effects.push(ShellEffect::ReadClipboard);
                    }
                    Effect::Auth(out) => {
                        queue.extend(self.auth_out(out).into_iter().map(|effect| (effect, false)));
                    }
                    Effect::Fetch { url, purpose } => {
                        if url.get(..8).is_some_and(|s| s.eq_ignore_ascii_case("https://")) {
                            self.pending_https_fetches.insert(purpose.clone());
                        }
                        self.effects.push(ShellEffect::Fetch { url, purpose });
                    }
                    Effect::Net(out) => {
                        if is_access && matches!(out, net::Out::Leave { .. }) {
                            self.denied = true;
                        }
                        if let Some(reply) = self.handle_net_out(out) {
                            for next in self.dispatch_raw(reply) {
                                queue.push_back((next, false));
                            }
                        }
                    }
                    Effect::Error(_) | Effect::Notice(_) => {
                        // Already turned into toasts by `Core::dispatch` (`Panel::Toasts`).
                    }
                    // The core is the only source of these three; the glue only drops repeats.
                    Effect::Fullscreen(on) => {
                        if on != self.last_fullscreen {
                            self.last_fullscreen = on;
                            self.effects.push(ShellEffect::Fullscreen { on });
                        }
                    }
                    Effect::KeepAwake(on) => {
                        if on != self.last_wake_lock {
                            self.last_wake_lock = on;
                            self.effects.push(ShellEffect::WakeLock { on });
                        }
                    }
                    Effect::Title(text) => {
                        self.core_title = text;
                    }
                    Effect::Media { id, playing, time, seek, looping, muted, volume, speed } => {
                        let asset = self.core.board().and_then(|b| b.get(&id)).and_then(|n| n.asset.clone());
                        self.effects.push(ShellEffect::Media {
                            id,
                            asset,
                            playing,
                            time,
                            seek,
                            looping,
                            muted,
                            volume,
                            speed,
                        });
                    }
                    Effect::ExtractMediaFrame { id, drag_out } => {
                        let asset = self.core.board().and_then(|b| b.get(&id)).and_then(|n| n.asset.clone());
                        self.effects.push(ShellEffect::ExtractFrame { id, asset, drag_out });
                    }
                    Effect::ConfigurePerf { cpu_pct, .. } => {
                        self.effects.push(ShellEffect::ConfigurePerf { cpu_pct });
                    }
                    // A browser cannot open a local path: say so instead of dropping the click (`#70`).
                    Effect::OpenLocalPath(_) => {
                        self.core.push_notice(
                            ref_core::i18n::tr("Local files can't be opened in the browser."),
                            ref_core::i18n::tr("Open this link in the MiRef desktop app."),
                        );
                    }
                    Effect::FetchAvatar { url } => {
                        for next in self.dispatch_raw(Event::AvatarCached {
                            url: url.clone(),
                            path: Some(url),
                        }) {
                            queue.push_back((next, false));
                        }
                    }
                    other => {
                        self.record_dropped_effect(&other);
                    }
                }
            }
            if self
                .editing
                .as_deref()
                .is_some_and(|id| !self.core.board_visible() || self.item_text(id).is_none())
            {
                let end_effects = self.end_edit_session();
                if !end_effects.is_empty() {
                    queue.extend(end_effects.into_iter().map(|e| (e, false)));
                    continue;
                }
            }
            break;
        }

        let next_mode = mode_key(&self.core);
        if next_mode != self.last_mode_key {
            self.last_mode_key = next_mode;
            need_all = true;
        }

        let has_viewport = self.scene.size[0] > 0.0 && self.scene.size[1] > 0.0;
        let mut fit_later = Vec::new();

        if board_changed {
            self.scene.marquee = None;
            self.scene.forget_extent();
            if self.core.board_visible() {
                if has_viewport {
                    let (_, fit_effects) = self.fit_if_needed();
                    fit_later = fit_effects;
                    self.send_all();
                } else {
                    self.sent = false;
                }
            } else {
                self.fitted_board = None;
                self.sent = false;
                if has_viewport {
                    let bytes = self.scene.clear(&self.core);
                    self.frames.push(bytes);
                }
            }
        } else if has_viewport {
            if !self.sent && self.core.board_visible() {
                let (_, fit_effects) = self.fit_if_needed();
                fit_later = fit_effects;
                self.send_all();
            } else if self.sent {
                if need_all || self.scene.ids_changed(&self.core) {
                    self.send_all();
                } else if !changed_ids.is_empty() {
                    self.send_items(&changed_ids);
                } else if need_view {
                    self.send_view();
                }
            }
        }

        if self.core.board_visible() {
            self.denied = false;
        }

        // `FitAll`'s own effects (`PrioritizeBlobs` for the fitted view, `View`): one more pass.
        if !fit_later.is_empty() {
            self.apply_effects(fit_later, false);
        }

        // The core changed the edited item's text or moved the caret/selection: tell the text area.
        if let Some(id) = self.editing.clone() {
            let selection = self.core.text_selection().map(|range| {
                let backward = self.core.text_selection_backward();
                (range, backward)
            });
            let text = self.item_text(&id);
            if let Some(text) = text.as_ref()
                && self.shell_text.as_deref() != Some(text.as_str())
            {
                let (sel_start, sel_end) = match &selection {
                    Some((range, backward)) => {
                        let lo = chars_to_utf16(text, range.start);
                        let hi = chars_to_utf16(text, range.end);
                        if *backward { (hi, lo) } else { (lo, hi) }
                    }
                    None => {
                        let end = text.encode_utf16().count();
                        (end, end)
                    }
                };
                self.shell_text = Some(text.clone());
                self.shell_selection = selection;
                self.effects.push(ShellEffect::BeginEdit {
                    id,
                    text: text.clone(),
                    sel_start,
                    sel_end,
                });
            } else if selection != self.shell_selection {
                if let (Some((range, backward)), Some(text)) = (&selection, text.as_ref()) {
                    let lo = chars_to_utf16(text, range.start);
                    let hi = chars_to_utf16(text, range.end);
                    // Anchor first: `start > end` matches the text sink's `ordered(a, b)` contract.
                    let (start, end) = if *backward { (hi, lo) } else { (lo, hi) };
                    self.effects.push(ShellEffect::TextSelection { start, end });
                }
                self.shell_selection = selection;
            }
        }

        // Title: the core's, but the app name while waiting for access (the guest must not see
        // the board's title before admission) and for an untitled board.
        let title = match self.core_title.trim() {
            t if !t.is_empty() && !self.core.waiting_for_access() => t.to_owned(),
            _ => APP_NAME.to_owned(),
        };
        if title != self.last_title {
            self.last_title = title.clone();
            self.effects.push(ShellEffect::Title { text: title });
        }

        // B3: `tick` (slideshow autoplay, toast expiry) and `blobReady` change state without input;
        // the shell draws only after `Host.wake()`.
        if had_effects || self.frames.len() > frames_before || self.effects.len() > effects_before {
            self.host.wake();
        }
    }

    fn send_all(&mut self) {
        if let Some(bytes) = self.scene.all(&self.core) {
            self.frames.push(bytes);
            self.sent = true;
        }
    }

    fn send_items(&mut self, ids: &[String]) {
        let bytes = self.scene.items(&self.core, ids);
        self.frames.push(bytes);
    }

    fn send_view(&mut self) {
        let bytes = self.scene.view(&self.core);
        self.frames.push(bytes);
    }

    fn record_dropped_effect(&mut self, effect: &Effect) {
        self.dropped_effects = self.dropped_effects.saturating_add(1);
        let name = effect_variant_name(effect);
        #[cfg(all(target_arch = "wasm32", debug_assertions))]
        web_sys::console::debug_1(&wasm_bindgen::JsValue::from_str(&format!(
            "[miref-web] dropped non-web effect: {name} (total {})",
            self.dropped_effects
        )));
        #[cfg(not(all(target_arch = "wasm32", debug_assertions)))]
        let _ = name;
    }
}

/// Inputs after which this device's role may differ: an access record, or a keep record or keeper
/// frame (a first-time link guest gets its role from the keep record, `keep::writer`).
fn role_input(input: &net::In) -> bool {
    matches!(input, net::In::Access { .. } | net::In::KeeperFrame { .. } | net::In::KeepRecord { .. }
        | net::In::KeeperDown { .. } | net::In::PeerCaps { .. } | net::In::PeerDown { .. }
        | net::In::CommentsUpdate { .. } | net::In::DocUpdate { .. })
}

fn effect_variant_name(effect: &Effect) -> &'static str {
    match effect {
        Effect::Window { .. } => "Window",
        Effect::ListAppWindows => "ListAppWindows",
        Effect::ReleaseImageCache => "ReleaseImageCache",
        Effect::Fullscreen(_) => "Fullscreen",
        Effect::KeepAwake(_) => "KeepAwake",
        Effect::Title(_) => "Title",
        Effect::DragWindow => "DragWindow",
        Effect::Perform(_) => "Perform",
        Effect::View => "View",
        Effect::Items { .. } => "Items",
        Effect::Selection => "Selection",
        Effect::Marquee(_) => "Marquee",
        Effect::BeginEdit(_) => "BeginEdit",
        Effect::EndEdit => "EndEdit",
        Effect::FocusUi(_) => "FocusUi",
        Effect::SettingsChanged => "SettingsChanged",
        Effect::Error(_) => "Error",
        Effect::Notice(_) => "Notice",
        Effect::BoardChanged => "BoardChanged",
        Effect::PickFile { .. } => "PickFile",
        Effect::SaveFile { .. } => "SaveFile",
        Effect::SaveFileAs { .. } => "SaveFileAs",
        Effect::SaveFiles { .. } => "SaveFiles",
        Effect::OpenUrl(_) => "OpenUrl",
        Effect::RevealBoard(_) => "RevealBoard",
        Effect::Copy(_) => "Copy",
        Effect::CopyImage { .. } => "CopyImage",
        Effect::CopyRich { .. } => "CopyRich",
        Effect::ImageOutputs { .. } => "ImageOutputs",
        Effect::ReadClipboard => "ReadClipboard",
        Effect::MakeSmall(_) => "MakeSmall",
        Effect::Net(_) => "Net",
        Effect::Auth(_) => "Auth",
        Effect::Account(_) => "Account",
        Effect::PickPixel { .. } => "PickPixel",
        Effect::PickScreenColor { .. } => "PickScreenColor",
        Effect::Media { .. } => "Media",
        Effect::Fetch { .. } => "Fetch",
        Effect::FetchAvatar { .. } => "FetchAvatar",
        Effect::RenderPng { .. } => "RenderPng",
        Effect::CheckUpdates => "CheckUpdates",
        Effect::CheckNotices => "CheckNotices",
        Effect::DismissNotice(_) => "DismissNotice",
        Effect::ApplyUpdate => "ApplyUpdate",
        Effect::RetryStartup => "RetryStartup",
        Effect::RunBoardImport { .. } => "RunBoardImport",
        Effect::CancelBoardImport(_) => "CancelBoardImport",
        Effect::CaptureRegion => "CaptureRegion",
        Effect::PickFolder { .. } => "PickFolder",
        Effect::SwitchLibraryFolder { .. } => "SwitchLibraryFolder",
        Effect::ComputeDominantColors { .. } => "ComputeDominantColors",
        Effect::OpenIntent(_) => "OpenIntent",
        Effect::SaveExternalPur => "SaveExternalPur",
        Effect::CopyFiles(_) => "CopyFiles",
        Effect::OpenLocalPath(_) => "OpenLocalPath",
        Effect::SampleScreenPixel(_) => "SampleScreenPixel",
        Effect::ExtractMediaFrame { .. } => "ExtractMediaFrame",
        Effect::SyncGlobalHotkeys(_) => "SyncGlobalHotkeys",
        Effect::SyncOverlayWindows(_) => "SyncOverlayWindows",
        Effect::SyncPurAssoc { .. } => "SyncPurAssoc",
        Effect::ConfigurePerf { .. } => "ConfigurePerf",
        Effect::ReadLog => "ReadLog",
        // Linked images are native only: the web never offers Link or reads local paths.
        Effect::ImportLinkedImages(_) => "ImportLinkedImages",
        Effect::CheckLinkedImages(_) => "CheckLinkedImages",
        Effect::ScanLinkedFolder(_) => "ScanLinkedFolder",
        Effect::ReadLinkedOriginals(_) => "ReadLinkedOriginals",
        Effect::CancelLinkedJob(_) => "CancelLinkedJob",
    }
}

// ============================================================================
// wasm-bindgen JS surface (`web/src/api.ts`)
// ============================================================================

/// Whether a finished histogram read must chain a new one because the selection now needs another source.
///
/// A `None` blob for the *same* source must not retry (it would loop forever), but a pending read for a
/// different source (the user switched images while reading) must continue even when this one failed.
#[cfg(any(target_arch = "wasm32", test))]
fn adjust_read_needs_retry(
    pending: Option<&ref_core::color::AdjustHistogramSource>,
    finished: &ref_core::color::AdjustHistogramSource,
) -> bool {
    pending.is_some_and(|next| next != finished)
}

#[cfg(target_arch = "wasm32")]
mod wasm_api {
    use super::*;
    use crate::host::js::{JsHost, parse_start_options};
    use crate::input::decode_ui_value;
    #[cfg(not(feature = "embed"))]
    use crate::sync_bridge::WebBlobIo;
    use js_sys::{Array, Object, Reflect, Uint8Array};
    #[cfg(not(feature = "embed"))]
    use std::rc::Weak;
    #[cfg(not(feature = "embed"))]
    use std::sync::Arc;
    use wasm_bindgen::prelude::*;

    fn set_prop(obj: &Object, key: &str, val: JsValue) {
        let _ = Reflect::set(obj, &JsValue::from_str(key), &val);
    }

    fn png_render_to_js(render: PngRender) -> JsValue {
        let obj = Object::new();
        let rect = Array::new();
        for v in render.rect {
            rect.push(&JsValue::from_f64(v));
        }
        let ids = Array::new();
        for id in render.node_ids {
            ids.push(&JsValue::from_f64(f64::from(id)));
        }
        set_prop(&obj, "rect", rect.into());
        set_prop(&obj, "scale", JsValue::from_f64(render.scale));
        set_prop(&obj, "nodeIds", ids.into());
        obj.into()
    }

    fn shell_effect_to_js(effect: ShellEffect) -> JsValue {
        let obj = Object::new();
        match effect {
            ShellEffect::PickScreenColor { request } => {
                set_prop(&obj, "kind", JsValue::from_str("pickScreenColor"));
                set_prop(&obj, "request", JsValue::from_f64(f64::from(request)));
            }
            ShellEffect::OpenUrl { url } => {
                set_prop(&obj, "kind", JsValue::from_str("openUrl"));
                set_prop(&obj, "url", JsValue::from_str(&url));
            }
            ShellEffect::AuthSignIn { url } => {
                set_prop(&obj, "kind", JsValue::from_str("authSignIn"));
                set_prop(&obj, "url", JsValue::from_str(&url));
            }
            ShellEffect::AuthCancel => {
                set_prop(&obj, "kind", JsValue::from_str("authCancel"));
            }
            ShellEffect::Copy { text } => {
                set_prop(&obj, "kind", JsValue::from_str("copy"));
                set_prop(&obj, "text", JsValue::from_str(&text));
            }
            ShellEffect::CopyRich { text, render } => {
                set_prop(&obj, "kind", JsValue::from_str("copyRich"));
                set_prop(&obj, "text", JsValue::from_str(&text));
                set_prop(&obj, "render", render.map_or(JsValue::NULL, png_render_to_js));
            }
            ShellEffect::CopyImage { png } => {
                set_prop(&obj, "kind", JsValue::from_str("copyImage"));
                set_prop(&obj, "png", Uint8Array::from(png.as_slice()).into());
            }
            ShellEffect::RenderPng { name, render } => {
                set_prop(&obj, "kind", JsValue::from_str("renderPng"));
                set_prop(&obj, "name", JsValue::from_str(&name));
                set_prop(&obj, "render", png_render_to_js(render));
            }
            ShellEffect::Download { name, bytes } => {
                set_prop(&obj, "kind", JsValue::from_str("download"));
                set_prop(&obj, "name", JsValue::from_str(&name));
                set_prop(&obj, "bytes", Uint8Array::from(bytes.as_slice()).into());
            }
            ShellEffect::DownloadAs { name, bytes, prompt } => {
                set_prop(&obj, "kind", JsValue::from_str("downloadAs"));
                set_prop(&obj, "name", JsValue::from_str(&name));
                set_prop(&obj, "bytes", Uint8Array::from(bytes.as_slice()).into());
                set_prop(&obj, "prompt", JsValue::from_str(&prompt));
            }
            ShellEffect::ExtractFrame { id, asset, drag_out } => {
                set_prop(&obj, "kind", JsValue::from_str("extractFrame"));
                set_prop(&obj, "id", JsValue::from_str(&id));
                set_prop(&obj, "asset", asset.map_or(JsValue::NULL, |a| JsValue::from_str(&a)));
                set_prop(&obj, "dragOut", JsValue::from_bool(drag_out));
            }
            ShellEffect::ConfigurePerf { cpu_pct } => {
                set_prop(&obj, "kind", JsValue::from_str("configurePerf"));
                set_prop(&obj, "cpuPct", JsValue::from_f64(f64::from(cpu_pct)));
            }
            ShellEffect::ImageOutputs { clipboard, text, items, fallback } => {
                set_prop(&obj, "kind", JsValue::from_str("imageOutputs"));
                set_prop(&obj, "target", JsValue::from_str(if clipboard { "clipboard" } else { "download" }));
                set_prop(&obj, "text", JsValue::from_str(&text));
                let json = serde_json::to_string(&items).unwrap_or_else(|_| "[]".into());
                set_prop(&obj, "items", js_sys::JSON::parse(&json).unwrap_or_else(|_| Array::new().into()));
                set_prop(&obj, "fallback", fallback.map_or(JsValue::NULL, png_render_to_js));
            }
            ShellEffect::DownloadFiles { files } => {
                set_prop(&obj, "kind", JsValue::from_str("downloadFiles"));
                let list = Array::new();
                for (name, bytes) in files {
                    let file = Object::new();
                    set_prop(&file, "name", JsValue::from_str(&name));
                    set_prop(&file, "bytes", Uint8Array::from(bytes.as_slice()).into());
                    list.push(&file.into());
                }
                set_prop(&obj, "files", list.into());
            }
            ShellEffect::Fullscreen { on } => {
                set_prop(&obj, "kind", JsValue::from_str("fullscreen"));
                set_prop(&obj, "on", JsValue::from_bool(on));
            }
            ShellEffect::WakeLock { on } => {
                set_prop(&obj, "kind", JsValue::from_str("wakeLock"));
                set_prop(&obj, "on", JsValue::from_bool(on));
            }
            ShellEffect::Title { text } => {
                set_prop(&obj, "kind", JsValue::from_str("title"));
                set_prop(&obj, "text", JsValue::from_str(&text));
            }
            ShellEffect::Media { id, asset, playing, time, seek, looping, muted, volume, speed } => {
                set_prop(&obj, "kind", JsValue::from_str("media"));
                set_prop(&obj, "id", JsValue::from_str(&id));
                set_prop(&obj, "asset", asset.as_deref().map_or(JsValue::NULL, JsValue::from_str));
                set_prop(&obj, "playing", JsValue::from_bool(playing));
                set_prop(&obj, "time", JsValue::from_f64(time));
                set_prop(&obj, "seek", seek.map_or(JsValue::NULL, JsValue::from_f64));
                set_prop(&obj, "loop", JsValue::from_bool(looping));
                set_prop(&obj, "muted", JsValue::from_bool(muted));
                set_prop(&obj, "volume", JsValue::from_f64(volume));
                set_prop(&obj, "speed", JsValue::from_f64(speed));
            }
            ShellEffect::BeginEdit { id, text, sel_start, sel_end } => {
                set_prop(&obj, "kind", JsValue::from_str("beginEdit"));
                set_prop(&obj, "id", JsValue::from_str(&id));
                set_prop(&obj, "text", JsValue::from_str(&text));
                set_prop(&obj, "selStart", JsValue::from_f64(sel_start as f64));
                set_prop(&obj, "selEnd", JsValue::from_f64(sel_end as f64));
            }
            ShellEffect::TextSelection { start, end } => {
                set_prop(&obj, "kind", JsValue::from_str("textSelection"));
                set_prop(&obj, "start", JsValue::from_f64(start as f64));
                set_prop(&obj, "end", JsValue::from_f64(end as f64));
            }
            ShellEffect::EndEdit => {
                set_prop(&obj, "kind", JsValue::from_str("endEdit"));
            }
            ShellEffect::PickFile { purpose, extensions, multiple } => {
                set_prop(&obj, "kind", JsValue::from_str("pickFile"));
                set_prop(&obj, "purpose", JsValue::from_str(&purpose));
                let list = Array::new();
                for ext in extensions {
                    list.push(&JsValue::from_str(&ext));
                }
                set_prop(&obj, "extensions", list.into());
                set_prop(&obj, "multiple", JsValue::from_bool(multiple));
            }
            ShellEffect::MakeSmall { board, assets } => {
                set_prop(&obj, "kind", JsValue::from_str("makeSmall"));
                set_prop(&obj, "board", JsValue::from_str(&board));
                set_prop(&obj, "assets", assets.iter().map(|a| JsValue::from_str(a)).collect::<Array>().into());
            }
            ShellEffect::ReadClipboard => {
                set_prop(&obj, "kind", JsValue::from_str("readClipboard"));
            }
            ShellEffect::Fetch { url, purpose } => {
                set_prop(&obj, "kind", JsValue::from_str("fetch"));
                set_prop(&obj, "url", JsValue::from_str(&url));
                set_prop(&obj, "purpose", JsValue::from_str(&purpose));
            }
            ShellEffect::FocusUi { id } => {
                set_prop(&obj, "kind", JsValue::from_str("focusUi"));
                set_prop(&obj, "id", id.as_deref().map_or(JsValue::NULL, JsValue::from_str));
            }
        }
        obj.into()
    }

    fn get(obj: &JsValue, key: &str) -> JsValue {
        Reflect::get(obj, &JsValue::from_str(key)).unwrap_or(JsValue::UNDEFINED)
    }

    /// `DropPayload` of `web/src/api.ts`; anything malformed is skipped, never a panic.
    fn decode_prepared(val: &JsValue) -> Option<ref_core::library::PrimedMedia> {
        if !val.is_object() || val.is_null() {
            return None;
        }
        let hash = get(val, "hash").as_string()?;
        if !ref_core::library::valid_blob_hash(&hash) {
            return None;
        }
        let mime = get(val, "mime").as_string()?;
        let width = get(val, "width").as_f64().filter(|n| n.is_finite() && *n > 0.0)?;
        let height = get(val, "height").as_f64().filter(|n| n.is_finite() && *n > 0.0)?;
        let size = get(val, "size").as_f64().filter(|n| n.is_finite() && *n >= 0.0)? as u64;
        let dhash = decode_dhash(&get(val, "dhash"));
        let animated = get(val, "animated").as_bool().unwrap_or(false);
        Some(ref_core::library::PrimedMedia { hash, mime, width, height, size, dhash, animated })
    }

    fn decode_drop(payload: &JsValue, host: &dyn HostPort, board: Option<&str>) -> Option<WebDrop> {
        if !payload.is_object() {
            return None;
        }
        let strings = |v: JsValue| -> Vec<String> {
            v.dyn_into::<Array>()
                .map(|a| a.iter().filter_map(|s| s.as_string()).collect())
                .unwrap_or_default()
        };
        let mut files = Vec::new();
        let mut prepared_files = Vec::new();
        if let Ok(list) = get(payload, "files").dyn_into::<Array>() {
            for file in list.iter() {
                let name = get(&file, "name").as_string().unwrap_or_default();
                if let Some(meta) = decode_prepared(&get(&file, "prepared")) {
                    // Bytes are already verified and persisted in IndexedDB by the media worker:
                    // never copy them into wasm linear memory. A file stored for another board
                    // (the user switched while it was prepared) is dropped, not re-imported here.
                    if board.is_some_and(|b| host.blob_has(b, &meta.hash)) {
                        prepared_files.push((name, meta));
                    }
                    continue;
                }
                if let Ok(bytes) = get(&file, "bytes").dyn_into::<Uint8Array>() {
                    files.push((name, bytes.to_vec()));
                }
            }
        }
        let at = get(payload, "at");
        let at = (at.is_object())
            .then(|| (get(&at, "x").as_f64(), get(&at, "y").as_f64()))
            .and_then(|(x, y)| Some([x?, y?]))
            .filter(|p| p[0].is_finite() && p[1].is_finite());
        Some(WebDrop {
            files,
            prepared_files,
            urls: strings(get(payload, "urls")),
            html: get(payload, "html").as_string(),
            text: get(payload, "text").as_string(),
            at,
            from_paste: get(payload, "fromPaste").as_bool().unwrap_or(false),
        })
    }

    /// A JS `bigint` (or a safe integer number) as a 64-bit perceptual hash; `null` is none.
    fn decode_dhash(value: &JsValue) -> Option<u64> {
        if let Some(big) = value.dyn_ref::<js_sys::BigInt>() {
            return u64::try_from(big.clone()).ok();
        }
        value.as_f64().filter(|n| n.is_finite() && *n >= 0.0 && n.fract() == 0.0).map(|n| n as u64)
    }

    /// For the media worker (spec 6.5): `{ hash, mime, width, height, dhash, animated }`, or `null`
    /// for an unreadable header; no `App` needed.
    #[wasm_bindgen(js_name = prepareMedia)]
    pub fn prepare_media_js(bytes: &[u8]) -> JsValue {
        let Some(media) = prepare_media(bytes) else { return JsValue::NULL };
        let obj = Object::new();
        set_prop(&obj, "hash", JsValue::from_str(&media.hash));
        set_prop(&obj, "mime", JsValue::from_str(&media.mime));
        set_prop(&obj, "width", JsValue::from_f64(media.width));
        set_prop(&obj, "height", JsValue::from_f64(media.height));
        set_prop(&obj, "dhash", media.dhash.map_or(JsValue::NULL, |d| js_sys::BigInt::from(d).into()));
        set_prop(&obj, "animated", JsValue::from_bool(media.animated));
        obj.into()
    }

    /// For the media worker: the blur of a picture the browser shrank to at most 100 px.
    #[wasm_bindgen(js_name = pictureLook)]
    pub fn picture_look_js(width: u32, height: u32, rgba: &[u8]) -> Option<String> {
        ref_core::small::look_of(width, height, rgba)
    }

    /// For the media worker: the file in a kept blob's ciphertext, checked against its hash.
    #[wasm_bindgen(js_name = openKeptBlob)]
    pub fn open_kept_blob_js(key: &[u8], id: &[u8], hash: &str, ciphertext: &[u8]) -> Result<Vec<u8>, JsValue> {
        let (Ok(key), Ok(id)) = (key.try_into(), id.try_into()) else { return Err("bad key".into()) };
        ref_sync::open_kept_blob(key, id, hash, ciphertext).map_err(|e| e.to_string().into())
    }

    fn adjust_blob_location<'a>(host: &dyn HostPort, board: &'a str, asset: &str) -> Option<(&'a str, u64)> {
        host.blob_size(board, asset).map(|size| (board, size))
            .or_else(|| host.blob_size("", asset).map(|size| ("", size)))
    }

    /// [`adjust_blob_location`] once an original that only had its small copy here arrived.
    async fn fetched_blob_location<'a>(host: &dyn HostPort, board: &'a str, asset: &str) -> Option<(&'a str, u64)> {
        if adjust_blob_location(host, board, asset).is_none() { host.blob_need(board, asset).await; }
        adjust_blob_location(host, board, asset)
    }

    async fn read_adjust_blob(host: &dyn HostPort, board: &str, asset: &str) -> Option<Vec<u8>> {
        let (board, size) = fetched_blob_location(host, board, asset).await?;
        host.blob_read(board, asset, 0, size).await
    }

    #[wasm_bindgen(inline_js = "
        export async function writeMediaCut(payload) {
            const mime = 'application/x-miref+json';
            const blob = payload.then(text => new Blob([text], { type: mime }));
            blob.catch(() => {});
            await navigator.clipboard.write([new ClipboardItem({ ['web ' + mime]: blob })]);
        }
    ")]
    extern "C" {
        #[wasm_bindgen(js_name = writeMediaCut)]
        fn write_media_cut(payload: &js_sys::Promise) -> js_sys::Promise;
    }

    async fn checked_clipboard_text(
        host: &dyn HostPort, request: &ref_core::ops::BrowserClipboard, max: u64,
    ) -> Option<String> {
        let mut originals = std::collections::BTreeMap::new();
        for hash in &request.hashes {
            let (board, size) = fetched_blob_location(host, &request.board, hash).await?;
            if size > max { return None; }
            let bytes = host.blob_read(board, hash, 0, size).await?;
            originals.insert(hash.clone(), bytes);
        }
        request.checked_payload(originals, max)
    }

    fn spawn_clipboard_reads(rc: &Rc<RefCell<AppCore>>) {
        let (host, pending, max) = {
            let Ok(mut inner) = rc.try_borrow_mut() else { return };
            (inner.host(), std::mem::take(&mut inner.pending_clipboards), inner.core.media_limits().max_file_bytes)
        };
        for (request, render) in pending {
            let weak = Rc::downgrade(rc);
            let host = host.clone();
            if request.is_cut() {
                let request = Rc::new(request);
                let read = request.clone();
                let read_host = host.clone();
                let payload = wasm_bindgen_futures::future_to_promise(async move {
                    checked_clipboard_text(&*read_host, &read, max).await
                        .map(|text| JsValue::from_str(&text)).ok_or(JsValue::NULL)
                });
                // Begin the write inside the Cut gesture and await the private clipboard flavour.
                let write = write_media_cut(&payload);
                wasm_bindgen_futures::spawn_local(async move {
                    let ready = wasm_bindgen_futures::JsFuture::from(write).await.is_ok();
                    let Some(rc) = weak.upgrade() else { return };
                    let mut inner = rc.borrow_mut();
                    let effects = if ready {
                        request.finish_cut(&mut inner.core)
                    } else {
                        vec![Effect::Error(ref_core::i18n::tr("Could not finish copying items. Try again.").into_owned())]
                    };
                    inner.apply_effects(effects, false);
                    host.wake();
                });
            } else {
                wasm_bindgen_futures::spawn_local(async move {
                    let checked = checked_clipboard_text(&*host, &request, max).await;
                    let Some(rc) = weak.upgrade() else { return };
                    let mut inner = rc.borrow_mut();
                    match checked {
                        Some(text) => {
                            let render = render.filter(|_| inner.core.board_id() == Some(&request.board));
                            inner.effects.push(ShellEffect::CopyRich { text, render });
                        }
                        None => inner.apply_effects(vec![Effect::Error(
                            ref_core::i18n::tr("Original image file is unavailable.").into_owned(),
                        )], false),
                    }
                    host.wake();
                });
            }
        }
    }

    fn spawn_adjust_reads(rc: &Rc<RefCell<AppCore>>) {
        let (host, histogram, pixel) = {
            let Ok(mut inner) = rc.try_borrow_mut() else { return };
            let host = inner.host();
            let histogram = if !inner.reading_adjust_histogram {
                inner.core.board_id().and_then(|board| {
                    let source = inner.core.pending_adjust_histogram()?;
                    adjust_blob_location(&*host, board, &source.asset)?;
                    Some((board.to_owned(), source))
                })
            } else {
                None
            };
            inner.reading_adjust_histogram |= histogram.is_some();
            // One read at a time: requests made meanwhile coalesce into the latest pending one.
            let pixel = if inner.reading_pixel_pick { None } else { inner.pending_adjust_pick.take() };
            inner.reading_pixel_pick |= pixel.is_some();
            (host, histogram, pixel)
        };
        if let Some((board, source)) = histogram {
            let weak = Rc::downgrade(rc);
            let host = host.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let bytes = read_adjust_blob(&*host, &board, &source.asset).await;
                let Some(rc) = weak.upgrade() else { return };
                let (accepted, retry) = {
                    let mut inner = rc.borrow_mut();
                    inner.reading_adjust_histogram = false;
                    let retry = adjust_read_needs_retry(inner.core.pending_adjust_histogram().as_ref(), &source);
                    let accepted = inner.core.board_id() == Some(board.as_str())
                        && bytes.as_ref().is_some_and(|bytes| inner.core.supply_adjust_histogram(source, bytes));
                    (accepted, retry)
                };
                if accepted {
                    host.wake();
                } else if retry {
                    // A changed selection may now be waiting for a different source, even if this blob read failed.
                    spawn_adjust_reads(&rc);
                }
            });
        }
        if let Some(pick) = pixel {
            let weak = Rc::downgrade(rc);
            wasm_bindgen_futures::spawn_local(async move {
                let bytes = read_adjust_blob(&*host, &pick.board, &pick.asset).await;
                let Some(rc) = weak.upgrade() else { return };
                let more = {
                    let mut inner = rc.borrow_mut();
                    match bytes {
                        Some(bytes) => inner.finish_adjust_pick(pick, &bytes),
                        None => inner.reading_pixel_pick = false,
                    }
                    inner.pending_adjust_pick.is_some()
                };
                host.wake();
                if more {
                    // A request for another image (or after a failed read) still waits.
                    spawn_adjust_reads(&rc);
                }
            });
        }
    }

    fn drain_and_spawn(rc: &Rc<RefCell<AppCore>>) {
        spawn_clipboard_reads(rc);
        spawn_adjust_reads(rc);
        let (spawns, host, store_state, node_key) = {
            let Ok(mut inner) = rc.try_borrow_mut() else {
                return;
            };
            let spawns = inner.drain_pending_spawns();
            if spawns.is_empty() {
                return;
            }
            (spawns, inner.host(), inner.store_state(), inner.node_key())
        };
        #[cfg(feature = "embed")]
        let _ = (spawns, host, store_state, node_key); // an embedded board has nobody to sync with
        #[cfg(not(feature = "embed"))]
        for (boot_gen, relay_url, user, serve) in spawns {
            spawn_web_sync(Rc::downgrade(rc), host.clone(), store_state.clone(), node_key, boot_gen, relay_url, user, serve);
        }
    }

    #[cfg(not(feature = "embed"))]
    #[allow(clippy::too_many_arguments)]
    fn spawn_web_sync(
        weak: Weak<RefCell<AppCore>>,
        host: Rc<dyn HostPort>,
        store_state: Rc<RefCell<StoreState>>,
        node_key: [u8; 32],
        boot_gen: u64,
        relay_url: String,
        user: ref_sync::UserInfo,
        serve: bool,
    ) {
        wasm_bindgen_futures::spawn_local(async move {
            let cfg = ref_sync::WebConfig {
                key: node_key,
                relay_url: relay_url.clone(),
                user: user.clone(),
                blobs: Arc::new(WebBlobIo::new(host.clone(), store_state)),
                policy: ref_sync::BlobPolicy::Visible,
                // An editor serves blobs; `SyncBridge::set_can_write` switches it when the role changes.
                serve,
            };
            match ref_sync::start_web(cfg).await {
                Ok((handle, mut rx)) => {
                    let Some(rc) = weak.upgrade() else {
                        handle.shutdown();
                        return;
                    };
                    let accepted = {
                        let Ok(mut inner) = rc.try_borrow_mut() else {
                            handle.shutdown();
                            return;
                        };
                        inner.on_sync_boot_ready(boot_gen, handle, user, relay_url)
                    };
                    if !accepted {
                        return;
                    }
                    drain_and_spawn(&rc);
                    host.wake();

                    while let Some(ev) = rx.recv().await {
                        let Some(rc) = weak.upgrade() else {
                            break;
                        };
                        if let Ok(mut inner) = rc.try_borrow_mut() {
                            inner.on_sync_event(ev);
                        }
                        drain_and_spawn(&rc);
                    }

                    if let Some(rc) = weak.upgrade() {
                        if let Ok(mut inner) = rc.try_borrow_mut() {
                            inner.on_sync_boot_or_stream_failed(
                                boot_gen,
                                ref_core::i18n::tr("Live sync stopped.").into_owned(),
                            );
                        }
                        drain_and_spawn(&rc);
                        host.wake();
                    }
                }
                Err(err) => {
                    if let Some(rc) = weak.upgrade() {
                        if let Ok(mut inner) = rc.try_borrow_mut() {
                            inner.on_sync_boot_or_stream_failed(boot_gen, format!("{err:#}"));
                        }
                        drain_and_spawn(&rc);
                        host.wake();
                    }
                }
            }
        });
    }

    /// Supply a catalog packaged by the production web shell.
    #[cfg(feature = "external-locales")]
    #[wasm_bindgen(js_name = installLocaleCatalog)]
    pub fn install_locale_catalog(code: &str, json: String) {
        ref_core::i18n::install_catalog(code, json);
    }

    /// Create a new `App` instance from `(host: Host, options: StartOptions)`.
    #[wasm_bindgen]
    pub fn start(host: JsValue, options: JsValue) -> Result<App, JsValue> {
        App::new(host, options)
    }

    /// Web viewer application surface implementing `App` of `web/src/api.ts`.
    #[wasm_bindgen]
    pub struct App {
        inner: Rc<RefCell<AppCore>>,
    }

    impl App {
        pub(crate) fn inner_ref(&self) -> &Rc<RefCell<AppCore>> {
            &self.inner
        }
    }

    #[wasm_bindgen]
    impl App {
        #[wasm_bindgen(constructor)]
        pub fn new(host: JsValue, options: JsValue) -> Result<App, JsValue> {
            let js_host: Rc<dyn HostPort> = Rc::new(JsHost::from_js(host)?);
            let parsed = parse_start_options(&options)?;
            let mut core = AppCore::new(js_host, parsed);
            let client_id = js_sys::Reflect::get(&options, &JsValue::from_str("googleClientId"))
                .ok().and_then(|value| value.as_string())
                .unwrap_or_else(|| option_env!("MIREF_WEB_OAUTH_CLIENT_ID").unwrap_or_default().into());
            let origin = js_sys::Reflect::get(&js_sys::global(), &JsValue::from_str("location")).ok()
                .and_then(|location| js_sys::Reflect::get(&location, &JsValue::from_str("origin")).ok())
                .and_then(|origin| origin.as_string()).unwrap_or_default();
            core.configure_auth(client_id, origin);
            Ok(Self { inner: Rc::new(RefCell::new(core)) })
        }

        #[wasm_bindgen(js_name = openLink)]
        pub fn open_link(&self, href: &str, guest_name: &str) {
            if let Ok(mut inner) = self.inner.try_borrow_mut() {
                inner.open_link(href, guest_name);
            }
            drain_and_spawn(&self.inner);
        }

        #[wasm_bindgen(js_name = authCallback)]
        pub fn auth_callback(&self, hash: &str) -> bool {
            let accepted = self.inner.try_borrow_mut().is_ok_and(|mut app| app.auth_callback(hash));
            drain_and_spawn(&self.inner);
            accepted
        }

        #[wasm_bindgen(js_name = authCancelled)]
        pub fn auth_cancelled(&self) {
            self.with(AppCore::auth_cancelled);
        }

        #[allow(clippy::too_many_arguments)]
        #[wasm_bindgen(js_name = setViewport)]
        pub fn set_viewport(
            &self,
            width: f64,
            height: f64,
            dpr: f64,
            visible_x: Option<f64>,
            visible_y: Option<f64>,
            visible_w: Option<f64>,
            visible_h: Option<f64>,
        ) {
            if let Ok(mut inner) = self.inner.try_borrow_mut() {
                let visible = match (visible_x, visible_y, visible_w, visible_h) {
                    (Some(vx), Some(vy), Some(vw), Some(vh)) => Some([vx, vy, vw, vh]),
                    _ => None,
                };
                inner.set_viewport_with_visible(width, height, dpr, visible);
            }
            drain_and_spawn(&self.inner);
        }

        /// Skip view animations (OS reduced-motion preference).
        #[wasm_bindgen(js_name = setReducedMotion)]
        pub fn set_reduced_motion(&self, on: bool) {
            if let Ok(mut inner) = self.inner.try_borrow_mut() {
                inner.set_reduced_motion(on);
            }
        }

        /// Declare whether the host has a hover-capable pointer.
        #[wasm_bindgen(js_name = setHoverCapable)]
        pub fn set_hover_capable(&self, hover: bool) {
            if let Ok(mut inner) = self.inner.try_borrow_mut() {
                inner.set_hover_capable(hover);
            }
        }

        /// Open items supplied by the embedding page (`ref_core::embed`).
        #[wasm_bindgen(js_name = embedOpen)]
        pub fn embed_open(&self, payload: &str, can_edit: bool) -> Result<(), JsValue> {
            let result = self.inner.borrow_mut().embed_open(payload, can_edit);
            drain_and_spawn(&self.inner);
            result.map_err(|e| JsValue::from_str(&e))
        }

        /// Insert items centred at a point: of the board (`world`), of the canvas in CSS pixels, or in the middle of the view.
        #[wasm_bindgen(js_name = embedInsert)]
        pub fn embed_insert(&self, payload: &str, x: Option<f64>, y: Option<f64>, world: Option<bool>) -> Result<(), JsValue> {
            use ref_core::embed::Place;
            let place = x.zip(y).map_or(Place::View, |(x, y)| if world == Some(true) { Place::World([x, y]) } else { Place::Screen([x, y]) });
            let result = self.inner.borrow_mut().embed_insert(payload, place);
            drain_and_spawn(&self.inner);
            result.map_err(|e| JsValue::from_str(&e))
        }

        #[wasm_bindgen(js_name = embedPatch)]
        pub fn embed_patch(&self, changes: &str) -> Result<(), JsValue> {
            let result = self.inner.borrow_mut().embed_patch(changes);
            drain_and_spawn(&self.inner);
            result.map_err(|e| JsValue::from_str(&e))
        }

        #[wasm_bindgen(js_name = embedSet)]
        pub fn embed_set(&self, key: &str, value: &str) {
            self.inner.borrow_mut().embed_set(key, value);
            drain_and_spawn(&self.inner);
        }

        /// The board as `{items, groups, assets, svg}` JSON.
        #[wasm_bindgen(js_name = embedExport)]
        pub fn embed_export(&self) -> String {
            ref_core::embed::export(self.inner.borrow().core())
        }

        #[wasm_bindgen(js_name = embedSelection)]
        pub fn embed_selection(&self) -> Vec<String> {
            self.inner.borrow().core().selection().to_vec()
        }

        /// Counts up with every change of the board.
        #[wasm_bindgen(js_name = embedRevision)]
        pub fn embed_revision(&self) -> f64 {
            ref_core::embed::revision(self.inner.borrow().core()) as f64
        }

        /// Dev/e2e-only local editable board fixture (compiled out of release builds).
        #[cfg(feature = "dev-links")]
        #[wasm_bindgen(js_name = openLocalFixture)]
        pub fn open_local_fixture(&self, board_id: &str, hashes: JsValue) {
            let list: Vec<String> = hashes
                .dyn_into::<Array>()
                .map(|a| a.iter().filter_map(|s| s.as_string()).collect())
                .unwrap_or_default();
            if let Ok(mut inner) = self.inner.try_borrow_mut() {
                inner.open_local_fixture(board_id, &list);
            }
            drain_and_spawn(&self.inner);
        }

        pub fn tick(&self, now_ms: f64) {
            if let Ok(mut inner) = self.inner.try_borrow_mut() {
                inner.tick(now_ms);
            }
            drain_and_spawn(&self.inner);
        }

        /// Send local edits now; returns ms to wait before calling again (0 = nothing waiting).
        #[wasm_bindgen(js_name = sendNow)]
        pub fn send_now(&self, now_ms: f64) -> f64 {
            let wait = match self.inner.try_borrow_mut() {
                Ok(mut inner) => inner.send_now(now_ms),
                Err(_) => 0.0,
            };
            drain_and_spawn(&self.inner);
            wait
        }

        pub fn reconnect(&self) {
            self.with(AppCore::reconnect);
        }

        /// Ask the core for one missing original of `board` (`BlobStore.requestBlob`).
        #[wasm_bindgen(js_name = requestBlob)]
        pub fn request_blob(&self, board: &str, hash: &str) {
            self.with(|app| app.request_blob(board, hash));
        }

        #[allow(clippy::too_many_arguments)]
        pub fn pointer(
            &self,
            kind: &str,
            id: i32,
            x: f64,
            y: f64,
            button: i32,
            mods: u32,
            device: &str,
            clicks: u32,
            pressure: f64,
        ) {
            if let Ok(mut inner) = self.inner.try_borrow_mut() {
                inner.pointer_pressure(kind, id, x, y, button, mods, device, clicks, pressure);
            }
            drain_and_spawn(&self.inner);
        }

        /// `precise` (optional, default `false`): the shell read this wheel event as trackpad input.
        pub fn wheel(&self, x: f64, y: f64, dx: f64, dy: f64, mods: u32, precise: Option<bool>) {
            if let Ok(mut inner) = self.inner.try_borrow_mut() {
                inner.wheel_detected(x, y, dx, dy, mods, precise.unwrap_or(false));
            }
            drain_and_spawn(&self.inner);
        }

        pub fn pinch(&self, x: f64, y: f64, scale: f64, dx: f64, dy: f64) {
            if let Ok(mut inner) = self.inner.try_borrow_mut() {
                inner.pinch(x, y, scale, dx, dy);
            }
            drain_and_spawn(&self.inner);
        }

        pub fn key(&self, key: &str, code: &str, mods: u32, down: bool) -> bool {
            let handled = self
                .inner
                .try_borrow_mut()
                .map(|mut inner| inner.key(key, code, mods, down))
                .unwrap_or(false);
            drain_and_spawn(&self.inner);
            handled
        }

        pub fn ui(&self, panel: &str, id: &str, value: JsValue) {
            let Some(decoded) = decode_ui_value(&value) else {
                return;
            };
            if let Ok(mut inner) = self.inner.try_borrow_mut() {
                inner.ui(panel, id, decoded);
            }
            drain_and_spawn(&self.inner);
        }

        #[wasm_bindgen(js_name = screenColor)]
        pub fn screen_color(&self, request: u32, color: Option<String>, available: bool) {
            let inner = Rc::downgrade(&self.inner);
            // The host may answer synchronously while another App call holds the mutable borrow.
            wasm_bindgen_futures::spawn_local(async move {
                let Some(inner) = deliver_screen_color(inner, request, color, available).await else { return };
                drain_and_spawn(&inner);
                let host = inner.borrow().host();
                host.wake();
            });
        }

        #[wasm_bindgen(js_name = takeFrames)]
        pub fn take_frames(&self) -> Array {
            let frames = self
                .inner
                .try_borrow_mut()
                .map(|mut inner| inner.take_frames())
                .unwrap_or_default();
            let out = Array::new_with_length(frames.len() as u32);
            for (idx, bytes) in frames.into_iter().enumerate() {
                out.set(idx as u32, Uint8Array::from(bytes.as_slice()).into());
            }
            out
        }

        pub fn panels(&self) -> Array {
            let names = self
                .inner
                .try_borrow()
                .map(|inner| inner.panels())
                .unwrap_or_default();
            let out = Array::new_with_length(names.len() as u32);
            for (idx, name) in names.into_iter().enumerate() {
                out.set(idx as u32, JsValue::from_str(name));
            }
            out
        }

        pub fn panel(&self, name: &str) -> JsValue {
            match self.inner.try_borrow().ok().and_then(|inner| inner.panel_json(name)) {
                Some(json) => JsValue::from_str(&json),
                None => JsValue::NULL,
            }
        }

        /// Place the measured media bar in the visible canvas rectangle (CSS pixels).
        #[wasm_bindgen(js_name = playerPosition)]
        pub fn player_position(&self, width: f32, height: f32, x: f32, y: f32, w: f32, h: f32) -> JsValue {
            let Ok(inner) = self.inner.try_borrow() else {
                return JsValue::NULL;
            };
            match ref_core::panels::player::position(&inner.core, [width, height], [x, y, w, h]) {
                Some([left, top]) => Array::of2(&left.into(), &top.into()).into(),
                None => JsValue::NULL,
            }
        }

        #[wasm_bindgen(js_name = takeEffects)]
        pub fn take_effects(&self) -> Array {
            let effects = self
                .inner
                .try_borrow_mut()
                .map(|mut inner| inner.take_effects())
                .unwrap_or_default();
            let out = Array::new_with_length(effects.len() as u32);
            for (idx, eff) in effects.into_iter().enumerate() {
                out.set(idx as u32, shell_effect_to_js(eff));
            }
            out
        }

        #[wasm_bindgen(js_name = themeCss)]
        pub fn theme_css(&self) -> String {
            self.inner
                .try_borrow()
                .map(|inner| inner.theme_css())
                .unwrap_or_default()
        }

        #[allow(clippy::too_many_arguments)]
        #[wasm_bindgen(js_name = rasterText)]
        pub fn raster_text(
            &self,
            text: &str,
            family: &str,
            size: f64,
            weight: f64,
            italic: bool,
            spacing: f64,
            scale: f64,
            color: Option<u32>,
            device_ppem: Option<f32>,
        ) -> JsValue {
            let Some(run) = media::raster_text(text, family, size, weight, italic, spacing, scale, color, device_ppem)
            else {
                return JsValue::NULL;
            };
            let obj = Object::new();
            set_prop(&obj, "width", JsValue::from_f64(f64::from(run.width)));
            set_prop(&obj, "height", JsValue::from_f64(f64::from(run.height)));
            set_prop(&obj, "left", JsValue::from_f64(f64::from(run.left)));
            set_prop(&obj, "top", JsValue::from_f64(f64::from(run.top)));
            set_prop(&obj, "data", Uint8Array::from(run.data.as_slice()).into());
            set_prop(&obj, "rgba", JsValue::from_bool(run.rgba));
            set_prop(&obj, "minPpem", JsValue::from_f64(f64::from(run.ppem_range[0])));
            set_prop(&obj, "maxPpem", JsValue::from_f64(f64::from(run.ppem_range[1])));
            obj.into()
        }

        #[wasm_bindgen(js_name = sharpText)]
        pub fn sharp_text(&self) -> bool {
            self.inner.try_borrow().map(|inner| inner.sharp_text()).unwrap_or(false)
        }

        #[wasm_bindgen(js_name = chromePinned)]
        pub fn chrome_pinned(&self) -> bool {
            self.inner.try_borrow().map(|inner| inner.chrome_pinned()).unwrap_or(true)
        }

        #[wasm_bindgen(js_name = glyphFrame)]
        pub fn glyph_frame(&self, budget_ms: f64, soft_pages: Option<u32>) {
            media::glyph_frame(budget_ms, soft_pages.map(|n| n as usize));
        }

        #[allow(clippy::too_many_arguments)]
        #[wasm_bindgen(js_name = glyphRun)]
        pub fn glyph_run(
            &self,
            node_id: u32,
            run_index: u32,
            text: &str,
            family: &str,
            size: f64,
            weight: f64,
            italic: bool,
            spacing: f64,
            x: f64,
            baseline: f64,
            color: u32,
            device_ppem: Option<f64>,
        ) -> JsValue {
            let Some(run) = media::glyph_run(
                node_id, run_index, text, family, size, weight, italic, spacing, x, baseline, color, device_ppem.unwrap_or(size),
            ) else {
                return JsValue::NULL;
            };
            let obj = Object::new();
            set_prop(&obj, "verts", js_sys::Float32Array::from(run.verts.as_slice()).into());
            set_prop(&obj, "pages", js_sys::Uint16Array::from(run.pages.as_slice()).into());
            set_prop(&obj, "kinds", js_sys::Uint8Array::from(run.kinds.as_slice()).into());
            set_prop(&obj, "pending", JsValue::from_bool(run.pending));
            obj.into()
        }

        #[wasm_bindgen(js_name = glyphDropNode)]
        pub fn glyph_drop_node(&self, node_id: u32) {
            media::glyph_drop_node(node_id);
        }

        #[wasm_bindgen(js_name = glyphClearNodes)]
        pub fn glyph_clear_nodes(&self) {
            media::glyph_clear_nodes();
        }

        #[wasm_bindgen(js_name = glyphUploads)]
        pub fn glyph_uploads(&self) -> Array {
            let uploads = media::glyph_uploads();
            let out = Array::new_with_length(uploads.len() as u32);
            for (idx, up) in uploads.into_iter().enumerate() {
                let obj = Object::new();
                set_prop(&obj, "page", JsValue::from_f64(f64::from(up.page)));
                let bitmap = up.kind == ref_text::atlas::PageKind::Bitmap;
                set_prop(&obj, "kind", JsValue::from_f64(f64::from(u8::from(bitmap))));
                set_prop(&obj, "x", JsValue::from_f64(f64::from(up.x)));
                set_prop(&obj, "y", JsValue::from_f64(f64::from(up.y)));
                set_prop(&obj, "width", JsValue::from_f64(f64::from(up.width)));
                set_prop(&obj, "height", JsValue::from_f64(f64::from(up.height)));
                set_prop(&obj, "data", Uint8Array::from(up.rgba.as_slice()).into());
                out.set(idx as u32, obj.into());
            }
            out
        }

        #[wasm_bindgen(js_name = glyphEpoch)]
        pub fn glyph_epoch(&self) -> f64 {
            media::glyph_epoch()
        }

        #[wasm_bindgen(js_name = glyphReset)]
        pub fn glyph_reset(&self) {
            media::glyph_reset();
        }

        #[wasm_bindgen(js_name = glyphStats)]
        pub fn glyph_stats(&self) -> JsValue {
            let s = media::glyph_stats();
            let obj = Object::new();
            set_prop(&obj, "glyphs", JsValue::from_f64(s.glyphs as f64));
            set_prop(&obj, "pages", JsValue::from_f64(s.pages as f64));
            set_prop(&obj, "plain", JsValue::from_f64(s.plain as f64));
            set_prop(&obj, "evicted", JsValue::from_f64(s.evicted as f64));
            set_prop(&obj, "pageSize", JsValue::from_f64(f64::from(s.page_size)));
            set_prop(&obj, "range", JsValue::from_f64(f64::from(s.range)));
            set_prop(&obj, "guard", JsValue::from_f64(f64::from(s.guard)));
            set_prop(&obj, "weightBias", JsValue::from_f64(f64::from(s.weight_bias)));
            set_prop(&obj, "bitmapPages", JsValue::from_f64(s.bitmap_pages as f64));
            obj.into()
        }

        #[wasm_bindgen(js_name = lodSide)]
        pub fn lod_side(
            &self,
            w: f64,
            h: f64,
            scale: f64,
            previous: u32,
            dpr: f64,
            native: u32,
        ) -> u32 {
            media::lod_side(w, h, scale, previous, dpr, native)
        }

        #[wasm_bindgen(js_name = decodeImage)]
        pub fn decode_image(&self, bytes: &[u8], max_side: u32) -> JsValue {
            let Some(rgba) = media::decode_image(bytes, max_side) else {
                return JsValue::NULL;
            };
            let obj = Object::new();
            set_prop(&obj, "width", JsValue::from_f64(f64::from(rgba.width)));
            set_prop(&obj, "height", JsValue::from_f64(f64::from(rgba.height)));
            set_prop(&obj, "data", Uint8Array::from(rgba.data.as_slice()).into());
            obj.into()
        }

        #[wasm_bindgen(js_name = blobReady)]
        pub fn blob_ready(&self, board: &str, hash: &str) {
            if let Ok(mut inner) = self.inner.try_borrow_mut() {
                inner.blob_ready(board, hash);
            }
            drain_and_spawn(&self.inner);
        }

        #[wasm_bindgen(js_name = addFont)]
        pub fn add_font(&self, ttf: &[u8]) {
            media::add_font(ttf);
        }

        /// `{ close, dismiss, decrease, increase, slideOf, textEditor, hue, shade, tools }`: accessible names for the
        /// shell's widgets.
        pub fn labels(&self) -> JsValue {
            let obj = Object::new();
            if let Ok(inner) = self.inner.try_borrow() {
                for (key, text) in inner.labels() {
                    set_prop(&obj, key, JsValue::from_str(&text));
                }
            }
            obj.into()
        }

        #[wasm_bindgen(js_name = mediaProgress)]
        pub fn media_progress(&self, id: &str, playing: bool, time: f64, duration: f64) {
            if let Ok(mut inner) = self.inner.try_borrow_mut() {
                inner.media_progress(id, playing, time, duration);
            }
            drain_and_spawn(&self.inner);
        }

        /// Run one input call on the core, then start any sync the dispatch asked for.
        fn with<R: Default>(&self, f: impl FnOnce(&mut AppCore) -> R) -> R {
            let out = self.inner.try_borrow_mut().map(|mut inner| f(&mut inner)).unwrap_or_default();
            drain_and_spawn(&self.inner);
            out
        }

        #[wasm_bindgen(js_name = uiKey)]
        pub fn ui_key(&self, panel: &str, id: &str, key: &str, code: &str, mods: u32, text: &str) -> bool {
            self.with(|inner| inner.ui_key(panel, id, key, code, mods, text))
        }

        #[wasm_bindgen(js_name = textInput)]
        pub fn text_input(&self, value: &str) {
            self.with(|inner| inner.text_input(value));
        }

        #[wasm_bindgen(js_name = textSelection)]
        pub fn text_selection(&self, start_utf16: f64, end_utf16: f64) {
            let clamp = |n: f64| if n.is_finite() && n > 0.0 { n.min(u32::MAX as f64) as u32 } else { 0 };
            self.with(|inner| inner.text_selection(clamp(start_utf16), clamp(end_utf16)));
        }

        #[wasm_bindgen(js_name = textKey)]
        pub fn text_key(&self, key: &str, code: &str, mods: u32) -> bool {
            self.with(|inner| inner.text_key(key, code, mods))
        }

        #[wasm_bindgen(js_name = textBlur)]
        pub fn text_blur(&self) {
            self.with(AppCore::text_blur);
        }

        #[wasm_bindgen(js_name = dragFiles)]
        pub fn drag_files(&self, over: bool) {
            self.with(|inner| inner.drag_files(over));
        }

        pub fn drop(&self, payload: JsValue) {
            let decoded = self.inner.try_borrow().ok().and_then(|inner| {
                decode_drop(&payload, inner.host.as_ref(), inner.core.board_id())
            });
            let Some(drop) = decoded else { return };
            self.with(|inner| inner.drop(drop));
        }

        /// A frame PNG for an `extractFrame` effect (`#34`).
        #[wasm_bindgen(js_name = framePng)]
        pub fn frame_png(&self, id: &str, bytes: &[u8], drag_out: bool) {
            self.with(|inner| inner.frame_png(id, bytes.to_vec(), drag_out));
        }

        /// Register a drop-in language pack (`#181`); `true` when `code` names a shipped language and the JSON parses.
        #[wasm_bindgen(js_name = registerLanguagePack)]
        pub fn register_language_pack(&self, code: &str, json: &str) -> bool {
            ref_core::i18n::register_pack(code, json).is_some()
        }

        pub fn file(&self, purpose: &str, name: &str, bytes: &[u8]) {
            self.with(|inner| inner.file(purpose, name, bytes.to_vec()));
        }

        /// `true` when the prepared blob is in this board's IndexedDB store and was handed to the core;
        /// `false` leaves the shell to send the bytes with `file`.
        #[wasm_bindgen(js_name = filePrepared)]
        pub fn file_prepared(&self, purpose: &str, name: &str, prepared: JsValue) -> bool {
            let meta = self.inner.try_borrow().ok().and_then(|inner| {
                let board = inner.core.board_id()?;
                decode_prepared(&prepared).filter(|meta| inner.host.blob_has(board, &meta.hash))
            });
            let Some(meta) = meta else { return false };
            self.with(|inner| inner.file_prepared(purpose, name, meta));
            true
        }

        /// The answer to a `makeSmall` effect: a line `<asset> <look>[ <file>]` per copy.
        #[wasm_bindgen(js_name = smallMade)]
        pub fn small_made(&self, board: &str, made: &str) {
            self.with(|inner| inner.small_made(board, made));
        }

        /// Hash of the small copy of a picture, if it has one.
        #[wasm_bindgen(js_name = smallFile)]
        pub fn small_file(&self, asset: &str) -> Option<String> {
            self.inner.try_borrow().ok().and_then(|inner| ref_core::small::of(&inner.core, asset)?.file.map(str::to_owned))
        }

        /// The blur of a picture as `{ width, height, data }`, or `null`.
        #[wasm_bindgen(js_name = smallLook)]
        pub fn small_look(&self, asset: &str) -> JsValue {
            let pixels = self.inner.try_borrow().ok().and_then(|inner| ref_core::small::blur(&inner.core, asset));
            let Some((width, height, data)) = pixels else { return JsValue::NULL };
            let obj = Object::new();
            set_prop(&obj, "width", JsValue::from_f64(f64::from(width)));
            set_prop(&obj, "height", JsValue::from_f64(f64::from(height)));
            set_prop(&obj, "data", Uint8Array::from(data.as_slice()).into());
            obj.into()
        }

        #[wasm_bindgen(js_name = fileFailed)]
        pub fn file_failed(&self, purpose: &str, message: &str) {
            self.with(|inner| inner.file_failed(purpose, message));
        }

        /// `null` when the shell may read the file, else the core's message.
        pub fn accepts(&self, name: &str, size: f64) -> Option<String> {
            self.inner.try_borrow().ok().and_then(|inner| inner.accepts(name, size))
        }

        #[wasm_bindgen(js_name = primeMedia)]
        pub fn prime_media(&self, hash: &str, dhash: JsValue) {
            let dhash = decode_dhash(&dhash);
            self.with(|inner| inner.prime_media(hash, dhash));
        }

        pub fn overlay(&self) -> Option<String> {
            self.inner.try_borrow().ok().and_then(|inner| inner.overlay_json())
        }

        pub fn flush(&self) {
            self.with(AppCore::flush);
        }

        /// The page was hidden (`true`) or shown again.
        #[wasm_bindgen(js_name = setAway)]
        pub fn set_away(&self, away: bool) {
            self.with(|app| app.set_away(away));
        }

        /// `{ unsent, uploads }`: unsent local edits and the hashes of own blobs no peer has yet.
        pub fn pending(&self) -> JsValue {
            let pending = self.inner.try_borrow().map(|inner| inner.pending()).unwrap_or_default();
            let obj = Object::new();
            set_prop(&obj, "unsent", JsValue::from_bool(pending.unsent));
            let uploads = Array::new();
            for hash in pending.uploads {
                uploads.push(&JsValue::from_str(&hash));
            }
            set_prop(&obj, "uploads", uploads.into());
            let pins = Array::new();
            for hash in pending.pins {
                pins.push(&JsValue::from_str(&hash));
            }
            set_prop(&obj, "pins", pins.into());
            obj.into()
        }

        /// Selected peer paths and WebRTC carrier byte counts for debug/e2e builds.
        #[cfg(debug_assertions)]
        #[wasm_bindgen(js_name = rtcDiagnostics)]
        pub fn rtc_diagnostics(&self) -> JsValue {
            let Ok(inner) = self.inner.try_borrow() else { return JsValue::NULL };
            let obj = Object::new();
            let paths = Object::new();
            if let Some(peers) = inner.core.board_id().and_then(|board| inner.sync.peer_paths(board)) {
                for (node, path) in peers {
                    set_prop(&paths, node, JsValue::from_str(path.as_str()));
                }
            }
            set_prop(&obj, "paths", paths.into());
            if let Some((sent, recv)) = inner.sync.webrtc_bytes() {
                set_prop(&obj, "sentBytes", JsValue::from_f64(sent as f64));
                set_prop(&obj, "recvBytes", JsValue::from_f64(recv as f64));
                set_prop(&obj, "statsAvailable", JsValue::TRUE);
            } else {
                set_prop(&obj, "statsAvailable", JsValue::FALSE);
            }
            obj.into()
        }

        /// Bytes the core's store holds in wasm memory (blobs never stay there).
        #[wasm_bindgen(js_name = storeBytes)]
        pub fn store_bytes(&self) -> f64 {
            self.inner.try_borrow().map(|inner| inner.store_state().borrow().bytes_in_memory() as f64).unwrap_or(0.0)
        }

        pub fn status(&self) -> JsValue {
            let st = self
                .inner
                .try_borrow()
                .map(|inner| inner.status())
                .unwrap_or(AppStatus { state: "idle", peers: 0 });
            let obj = Object::new();
            set_prop(&obj, "state", JsValue::from_str(st.state));
            set_prop(&obj, "peers", JsValue::from_f64(st.peers as f64));
            obj.into()
        }
    }
}

#[cfg(target_arch = "wasm32")]
pub use wasm_api::{App, prepare_media_js, start};

#[cfg(target_arch = "wasm32")]
impl App {
    /// Read the glue's state from Rust (tests and diagnostics; not part of the JS surface).
    pub fn with_core<R>(&self, f: impl FnOnce(&AppCore) -> R) -> Option<R> {
        self.inner_ref().try_borrow().ok().map(|inner| f(&inner))
    }
}

// ============================================================================
// Native unit tests for AppCore (run via `cargo test -p miref-web`)
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use ref_core::access::{AccessBody, Guest, Member, Role, SignedAccess};
    use ref_core::doc::Board;
    use ref_core::{Platform, fixtures};
    use ref_core::camera::Camera;
    use std::cell::Cell;
    use std::collections::{BTreeMap, BTreeSet};

    struct TestHost {
        now: Cell<u64>,
        writes: RefCell<Vec<(String, Option<Vec<u8>>)>>,
        blobs: RefCell<BTreeSet<(String, String)>>,
        wakes: Cell<u32>,
        /// `Host.blobPut` calls: `(board, hash, byte length)`.
        puts: RefCell<Vec<(String, String, usize)>>,
    }

    impl TestHost {
        fn new() -> Self {
            Self {
                now: Cell::new(1_000_000),
                writes: RefCell::new(Vec::new()),
                blobs: RefCell::new(BTreeSet::new()),
                wakes: Cell::new(0),
                puts: RefCell::new(Vec::new()),
            }
        }
    }

    impl HostPort for TestHost {
        fn now_ms(&self) -> u64 { self.now.get() }
        fn store_write(&self, name: &str, bytes: Option<&[u8]>) {
            self.writes.borrow_mut().push((name.to_owned(), bytes.map(|b| b.to_vec())));
        }
        fn blob_has(&self, board: &str, hash: &str) -> bool {
            self.blobs.borrow().contains(&(board.to_owned(), hash.to_owned()))
        }
        fn blob_open(&self, _board: &str, _hash: &str, _total: u64) -> i32 { -1 }
        fn blob_write(&self, _sink: i32, _chunk: &[u8]) -> bool { true }
        fn blob_close(&self, _sink: i32, _ok: bool) {}
        fn wake(&self) { self.wakes.set(self.wakes.get() + 1); }
        fn blob_put(&self, board: &str, hash: &str, bytes: &[u8]) {
            self.puts.borrow_mut().push((board.to_owned(), hash.to_owned(), bytes.len()));
            self.blobs.borrow_mut().insert((board.to_owned(), hash.to_owned()));
        }
        fn blob_size(&self, board: &str, hash: &str) -> Option<u64> {
            let puts = self.puts.borrow();
            puts.iter().find(|(b, h, _)| b == board && h == hash).map(|(_, _, n)| *n as u64)
        }
    }

    /// Build a validly signed access record + owner pin so `openLink` admits `viewer_key` offline.
    fn seed_admitted_fixture_files(
        board_id: &str,
        owner_key: &[u8; 32],
        viewer_key: &[u8; 32],
        items: Vec<ref_editor::Node>,
    ) -> (BTreeMap<String, Vec<u8>>, String) {
        seed_with_role(board_id, owner_key, viewer_key, items, Role::Viewer)
    }

    /// The fixture record with the guest given `role` (`Viewer` or `Editor`).
    fn seed_with_role(
        board_id: &str,
        owner_key: &[u8; 32],
        viewer_key: &[u8; 32],
        items: Vec<ref_editor::Node>,
        role: Role,
    ) -> (BTreeMap<String, Vec<u8>>, String) {
        let owner_node = ref_sync::node_id_from_key(owner_key);
        let viewer_node = ref_sync::node_id_from_key(viewer_key);

        let board = Board::from_items("Fixture Board", items, 1).unwrap();
        let doc_bytes = board.snapshot().unwrap();

        let body = AccessBody {
            board: board_id.to_owned(),
            owner_node: owner_node.clone(),
            rev: 1,
            members: vec![Member {
                email: "owner@example.com".into(),
                name: "Owner".into(),
                role: Role::Owner,
                nodes: vec![owner_node.clone()],
                picture: String::new(),
                expires_ms: None,
                sub: String::new(),
            }],
            signer: owner_node.clone(),
            recovery: vec![],
            pending_owner: String::new(),
            links: vec![],
            guests: vec![Guest {
                node: viewer_node.clone(),
                name: "Viewer".into(),
                role,
                link: "link1".into(),
                expires_ms: None,
            }],
            domains: vec![],
            at_ms: None,
        };
        let mut sign_msg = b"miref-board-access-v1\0".to_vec();
        sign_msg.extend(serde_json::to_vec(&body).unwrap());
        let signature = ref_sync::sign_with_key(owner_key, &sign_msg);
        let signed = SignedAccess { body, signature };

        let mut pin_msg = b"miref-owner-pin-v1\0".to_vec();
        pin_msg.extend(board_id.as_bytes());
        pin_msg.push(0);
        pin_msg.extend(owner_node.as_bytes());
        let pin_sig = ref_sync::sign_with_key(viewer_key, &pin_msg);
        let pin_json = serde_json::json!({
            "board": board_id,
            "ownerNode": owner_node,
            "signature": pin_sig,
        });

        let mut files = BTreeMap::new();
        files.insert(format!("boards/{board_id}/doc.loro"), doc_bytes);
        files.insert(format!("access/{board_id}.json"), serde_json::to_vec(&signed).unwrap());
        files.insert(format!("access/{board_id}.pin.json"), serde_json::to_vec(&pin_json).unwrap());

        let link = format!("https://miref.e18.us/b/{board_id}#t={owner_node}");
        (files, link)
    }

    fn world_transform(frame: &ref_canvas::protocol::Frame) -> Option<[f64; 6]> {
        frame.ops.iter().find_map(|op| match op {
            ref_canvas::protocol::Op::Node(n) if n.id == ref_scene::board::WORLD => Some(n.transform.0),
            _ => None,
        })
    }

    #[test]
    fn held_letter_follows_key_chords_and_clears_on_up_and_cancel() {
        let host = Rc::new(TestHost::new());
        let mut app = AppCore::new(
            host,
            ParsedStartOptions {
                node_key: [7; 32],
                files: BTreeMap::new(),
                locales: vec!["en-US".into()],
                platform: Platform::Mac,
                touch: false,
                limits: None,
            },
        );
        // Plain and Shift letters start a hold; Ctrl/Cmd/Alt chords and other keys do not.
        app.key("v", "KeyV", 0, true);
        assert_eq!(app.held_keys.get(), Some('v'));
        app.key("v", "KeyV", 0, false);
        assert_eq!(app.held_keys.get(), None);
        app.key("c", "KeyC", ref_core::nav::CMD as u32, true);
        assert_eq!(app.held_keys.get(), None);
        // The letter stays held across several drags until its key-up.
        app.key("v", "KeyV", 0, true);
        for id in [1, 2] {
            app.pointer("down", id, 5.0, 5.0, 0, 0, "mouse", 1);
            app.pointer("up", id, 5.0, 5.0, 0, 0, "mouse", 1);
            assert_eq!(app.held_keys.get(), Some('v'));
        }
        app.key("v", "KeyV", 0, false);
        assert_eq!(app.held_keys.get(), None);
        // A missed key-up is healed by pointer cancel (window blur), which also drops Space.
        app.key("z", "KeyZ", 0, true);
        app.key(" ", "Space", 0, true);
        app.pointer("cancel", 1, 0.0, 0.0, 0, 0, "mouse", 1);
        assert_eq!((app.held_keys.get(), app.space_down), (None, false));
    }

    #[test]
    fn bad_link_produces_error_toast_in_toasts_panel() {
        let host = Rc::new(TestHost::new());
        let mut app = AppCore::new(
            host,
            ParsedStartOptions {
                node_key: [7; 32],
                files: BTreeMap::new(),
                locales: vec!["en-US".into()],
                platform: Platform::Mac,
                touch: false,
                limits: None,
            },
        );
        app.open_link("https://example.invalid/not-a-board", "Ada");
        let toasts = app.panel_json("toasts").expect("toasts panel should exist");
        let parsed: serde_json::Value = serde_json::from_str(&toasts).unwrap();
        assert!(toasts.contains("error") || parsed.to_string().contains("error"), "{toasts}");
    }

    #[test]
    fn fixture_document_decodes_panels_pan_and_store_writes() {
        let owner_key = [1u8; 32];
        let viewer_key = [2u8; 32];
        let items = fixtures::board_items();
        let expected_items = items.len();
        let (files, link) = seed_admitted_fixture_files("fixture_1", &owner_key, &viewer_key, items);

        let host = Rc::new(TestHost::new());
        let mut app = AppCore::new(
            host.clone(),
            ParsedStartOptions {
                node_key: viewer_key,
                files,
                locales: vec!["en-US".into()],
                platform: Platform::Mac,
                touch: false,
                limits: None,
            },
        );
        app.set_viewport(1280.0, 800.0, 2.0);
        app.open_link(&link, "Guest A");

        // (b) takeFrames decodes cleanly with expected item nodes.
        let frames = app.take_frames();
        assert!(!frames.is_empty(), "expected at least one frame");
        let decoded = ref_canvas::protocol::decode(frames.last().unwrap()).expect("valid frame");
        let item_roots = decoded
            .ops
            .iter()
            .filter(|op| matches!(op, ref_canvas::protocol::Op::Node(n) if n.parent == ref_scene::board::WORLD))
            .count();
        assert_eq!(item_roots, expected_items, "expected one root node per fixture item");
        let before_world = world_transform(&decoded).expect("WORLD node");

        // (c) every step-1 panel returns valid JSON or None without panicking.
        for name in ["topBar", "camera", "pages", "minimap", "toasts", "share", "slideshow", "player", "empty"] {
            if let Some(json) = app.panel_json(name) {
                let _: serde_json::Value = serde_json::from_str(&json).expect("valid panel JSON");
            }
        }

        // (c2) a viewer gets only step-1 panels: no gallery, library, menus or dock on top of the board.
        let listed = app.panels();
        for name in &listed {
            assert!(Panel::from_name(name).is_some_and(|p| VIEWER_PANELS.contains(&p)), "unexpected panel {name}");
        }
        assert!(listed.contains(&"topBar"), "{listed:?}");
        for name in ["gallery", "library", "mainMenu", "contextMenu", "dock"] {
            assert!(app.panel_json(name).is_none(), "{name} must not reach a viewer");
        }
        // Focus mode hides the chrome and lists `overlay` (the exit button); its click leaves focus mode.
        app.ui("topBar", "topbar:focus", UiValue::Click);
        assert!(app.panels().contains(&"overlay"), "{:?}", app.panels());
        assert!(app.panel_json("overlay").is_some_and(|j| j.contains("focus:exit")));
        app.ui("overlay", "focus:exit", UiValue::Click);
        assert!(!app.panels().contains(&"overlay"), "{:?}", app.panels());
        assert!(app.panels().contains(&"topBar"));

        // (d) pointer drag on empty canvas yields a view frame with a moved world transform.
        app.pointer("down", 1, 10.0, 10.0, 0, 0, "mouse", 1);
        app.pointer("move", 1, 110.0, 60.0, 0, 0, "mouse", 1);
        app.pointer("up", 1, 110.0, 60.0, 0, 0, "mouse", 1);
        let drag_frames = app.take_frames();
        assert!(!drag_frames.is_empty(), "pointer drag must emit a view frame");
        let after = ref_canvas::protocol::decode(drag_frames.last().unwrap()).expect("valid drag frame");
        let after_world = world_transform(&after).expect("WORLD node after drag");
        assert!(
            (after_world[4] - before_world[4]).abs() > 10.0 || (after_world[5] - before_world[5]).abs() > 10.0,
            "world transform must move: before={before_world:?}, after={after_world:?}"
        );

        // (f) store writes (e.g. studio-sync.json) reached Host.storeWrite.
        assert!(
            host.writes.borrow().iter().any(|(name, data)| name == "studio-sync.json" && data.is_some()),
            "expected studio-sync.json write to reach Host.storeWrite"
        );
    }

    #[test]
    fn copy_emits_one_rich_clipboard_effect_with_the_payload_and_a_render_request() {
        let hash = "9".repeat(64);
        let img = make_image_node("img", 0.0, 0.0, 200.0, 200.0, &hash);
        let (mut app, _host) = app_with_role("copy_rich", vec![img], Role::Editor, false);
        app.set_viewport(800.0, 600.0, 1.0);
        let at = screen_center(&app, "img");
        app.pointer("down", 1, at[0], at[1], 0, 0, "mouse", 1);
        app.pointer("up", 1, at[0], at[1], 0, 0, "mouse", 1);
        app.take_effects();

        app.dispatch_event(Event::Run(ref_core::action::Action::Copy));
        let fx = app.take_effects();
        // One image: its original from the browser store plus the payload, with a Pixi render as fallback.
        let (text, render, items) = fx.iter().find_map(|e| match e {
            ShellEffect::ImageOutputs { clipboard: true, text, items, fallback } => Some((text.clone(), fallback.clone(), items.clone())),
            _ => None,
        }).expect("imageOutputs clipboard shell effect");
        assert!(text.starts_with("miref-items:v2:"), "{text}");
        assert!(items.len() == 1 && items[0].edit.is_none(), "{items:?}");
        let render = render.expect("web keeps a Pixi render for an original that is not stored locally");
        assert!(render.rect[2] >= 200.0 && render.rect[3] >= 200.0);
        assert!(render.scale > 0.0);
        assert_eq!(render.node_ids.len(), 1);
    }

    fn linked_clipboard_source() -> (AppCore, String, Vec<u8>) {
        let original = png_bytes(40, 24);
        let hash = blake3::hash(&original).to_hex().to_string();
        let mut img = make_image_node("linked_img", 0.0, 0.0, 200.0, 200.0, &hash);
        img.linked_image = Some(ref_editor::LinkedImage {
            for_asset: hash.clone(),
            preview: "a".repeat(64),
            binding: "0123456789abcdef-1".into(),
        });
        let note = make_note_node("note", 240.0, 0.0, "Alongside the image");
        let (mut app, host) = app_with_role("linked_source", vec![img, note], Role::Editor, false);
        host.blob_put("linked_source", &hash, &original);
        app.dispatch_event(Event::Run(Action::SelectAll));
        app.take_effects();
        (app, hash, original)
    }

    #[test]
    fn browser_linked_clipboard_pastes_the_original_into_another_library() {
        let (mut source, hash, original) = linked_clipboard_source();
        source.dispatch_event(Event::Run(Action::Copy));
        let (request, _) = source.pending_clipboards.pop().unwrap();
        assert!(!request.is_cut());
        let payload = request.checked_payload(BTreeMap::from([(hash.clone(), original.clone())]), 1024 * 1024).unwrap();

        let (mut target, host) = app_with_role("linked_target", vec![], Role::Editor, false);
        let effects = ref_core::ops::paste(&mut target.core, &payload);
        assert!(!effects.iter().any(|effect| matches!(effect, Effect::Error(_))), "{effects:?}");
        let items = target.core.board().unwrap().items();
        assert_eq!(items.len(), 2);
        let image = items.iter().find(|item| item.kind == ref_editor::Kind::Image).unwrap();
        assert!(image.linked_image.is_none());
        assert_eq!(image.asset.as_deref(), Some(hash.as_str()));
        assert_eq!(&*host.puts.borrow(), &[("linked_target".into(), hash, original.len())]);
    }

    #[test]
    fn browser_linked_cut_waits_for_a_checked_clipboard_write() {
        let (mut source, hash, original) = linked_clipboard_source();
        source.dispatch_event(Event::Run(Action::Cut));
        assert!(source.core.board().unwrap().get("linked_img").is_some());
        let (request, _) = source.pending_clipboards.pop().unwrap();
        assert!(request.is_cut());
        assert!(request.checked_payload(BTreeMap::from([(hash.clone(), vec![0])]), 1024 * 1024).is_none());
        assert!(source.core.board().unwrap().get("linked_img").is_some());
        let payload = request.checked_payload(BTreeMap::from([(hash, original)]), 1024 * 1024).unwrap();
        assert!(!payload.contains("pendingCut"));
        assert!(source.core.board().unwrap().get("linked_img").is_some());
        let effects = request.finish_cut(&mut source.core);
        assert!(!effects.iter().any(|effect| matches!(effect, Effect::Error(_))), "{effects:?}");
        assert!(source.core.board().unwrap().get("linked_img").is_none());
    }

    #[test]
    fn image_copy_and_save_actions_hand_blob_references_to_the_shell() {
        let bytes = png_bytes(40, 24);
        let (mut app, _host) = app_with_role("img_export", vec![], Role::Editor, false);
        app.set_viewport(800.0, 600.0, 1.0);
        app.drop(WebDrop {
            files: vec![("hero.png".into(), bytes.clone())],
            at: Some([200.0, 200.0]),
            ..Default::default()
        });
        app.take_effects();
        let hash = blake3::hash(&bytes).to_hex().to_string();

        app.dispatch_event(Event::Run(ref_core::action::Action::CopyImage));
        let copy_fx = app.take_effects();
        assert!(copy_fx.iter().any(|e| matches!(
            e,
            ShellEffect::ImageOutputs { clipboard: true, text, items, fallback: Some(r) }
                if text.is_empty() && items.len() == 1 && items[0].hash == hash && items[0].mime == "image/png"
                    && r.node_ids.len() == 1
        )), "Copy image on web reads the original from the browser store: {copy_fx:?}");

        for action in [ref_core::action::Action::SaveImageAs, ref_core::action::Action::SaveOriginal] {
            app.dispatch_event(Event::Run(action));
            let save_fx = app.take_effects();
            assert!(save_fx.iter().any(|e| matches!(
                e,
                ShellEffect::ImageOutputs { clipboard: false, items, .. }
                    if items.len() == 1 && items[0].name == "hero.png" && items[0].hash == hash && items[0].edit.is_none()
            )), "{action:?} on web downloads the original by reference: {save_fx:?}");
        }
    }

    #[test]
    fn save_file_as_maps_to_download_as_with_translated_prompt() {
        let (mut app, _) = app_with_role("save_as", Vec::new(), Role::Editor, false);
        app.apply_effects(
            vec![Effect::SaveFileAs { name: "Board.mir".into(), bytes: vec![1, 2, 3] }],
            false,
        );
        let fx = app.take_effects();
        assert!(fx.iter().any(|e| matches!(
            e,
            ShellEffect::DownloadAs { name, bytes, prompt }
                if name == "Board.mir" && bytes == &[1, 2, 3] && !prompt.is_empty()
        )), "SaveFileAs must map to DownloadAs with a prompt: {fx:?}");

        app.apply_effects(
            vec![Effect::SaveFile { name: "Board copy.mir".into(), bytes: vec![4, 5] }],
            false,
        );
        let copy_fx = app.take_effects();
        assert!(copy_fx.iter().any(|e| matches!(
            e,
            ShellEffect::Download { name, bytes } if name == "Board copy.mir" && bytes == &[4, 5]
        )), "SaveFile must stay Download: {copy_fx:?}");
    }

    fn make_image_node(id: &str, x: f64, y: f64, w: f64, h: f64, asset: &str) -> ref_editor::Node {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "kind": "image",
            "x": x,
            "y": y,
            "width": w,
            "height": h,
            "rotation": 0.0,
            "opacity": 1.0,
            "z": 0.0,
            "locked": false,
            "name": id,
            "fill": "transparent",
            "stroke": "transparent",
            "strokeWidth": 0.0,
            "text": "",
            "fontSize": 14.0,
            "points": [],
            "asset": asset,
            "url": null,
            "comment": ""
        }))
        .expect("image node")
    }

    #[test]
    fn b6_fit_and_pan_prioritize_newly_visible_blobs_and_clear_on_empty_view() {
        let owner_key = [11u8; 32];
        let viewer_key = [12u8; 32];
        let hash_a = "1".repeat(64);
        let hash_b = "2".repeat(64);
        let a_off = make_image_node("img-a-off", -5000.0, 0.0, 200.0, 200.0, &hash_a);
        let a = make_image_node("img-a", 0.0, 0.0, 200.0, 200.0, &hash_a);
        let b = make_image_node("img-b", 5000.0, 0.0, 200.0, 200.0, &hash_b);

        let (files, link) =
            seed_admitted_fixture_files("b6_board", &owner_key, &viewer_key, vec![a_off, a, b]);
        let host = Rc::new(TestHost::new());
        let mut app = AppCore::new(
            host,
            ParsedStartOptions {
                node_key: viewer_key,
                files,
                locales: vec!["en-US".into()],
                platform: Platform::Mac,
                touch: false,
                limits: None,
            },
        );
        app.set_viewport(800.0, 600.0, 1.0);
        app.open_link(&link, "Guest B");
        // The core ranks downloads once the transport started (its wanted list is built then).
        let node = ref_sync::node_id_from_key(&viewer_key);
        app.dispatch_event(Event::Net(net::In::Started { board: String::new(), node, ticket: "t".into() }));
        app.tick(0.0);

        // FitAll shows all images -> both hashes prioritized (deduped).
        let (_, prio) = app.sync_bridge().last_prioritized().expect("prioritized after fit");
        assert!(prio.contains(&hash_a) && prio.contains(&hash_b), "both visible after fit: {prio:?}");

        // Pan so only img-a (0,0) is visible while img-a-off (-50000,0) and img-b (5000,0) are off-screen:
        // verifies off-screen duplicate does not suppress on-screen hash_a, and hash_b drops out.
        app.core.set_camera(Camera { x: 100.0, y: 100.0, zoom: 1.0, flip_x: false });
        app.pinch(100.0, 100.0, 1.0, 1.0, 0.0);
        let (_, only_a) = app.sync_bridge().last_prioritized().expect("prioritized on img-a");
        assert_eq!(only_a, &vec![hash_a.clone()], "only img-a should be visible: {only_a:?}");

        // Pan over to img-b -> hash_b is newly requested.
        app.pinch(100.0, 100.0, 1.0, -5000.0, 0.0);
        let (_, only_b) = app.sync_bridge().last_prioritized().expect("prioritized on img-b");
        assert_eq!(only_b, &vec![hash_b.clone()], "pan to img-b must request hash_b: {only_b:?}");

        // Pan to empty space -> empty PrioritizeBlobs cancels off-screen downloads.
        app.pinch(400.0, 300.0, 1.0, 100_000.0, 100_000.0);
        let (_, empty_prio) = app.sync_bridge().last_prioritized().expect("prioritized after pan to empty");
        assert!(empty_prio.is_empty(), "empty viewport must send empty PrioritizeBlobs, got {empty_prio:?}");
    }

    fn admitted_app(board_id: &str, items: Vec<ref_editor::Node>) -> (AppCore, Rc<TestHost>, String) {
        let owner_key = [21u8; 32];
        let viewer_key = [22u8; 32];
        let (files, link) = seed_admitted_fixture_files(board_id, &owner_key, &viewer_key, items);
        let host = Rc::new(TestHost::new());
        let app = AppCore::new(
            host.clone(),
            ParsedStartOptions {
                node_key: viewer_key,
                files,
                locales: vec!["en-US".into()],
                platform: Platform::Mac,
                touch: true,
                limits: None,
            },
        );
        (app, host, link)
    }

    fn count(fx: &[ShellEffect], want: &ShellEffect) -> usize {
        fx.iter().filter(|e| *e == want).count()
    }

    #[test]
    fn b2_s1_double_tap_opens_full_screen_image_with_the_cores_shell_effects() {
        let hash = "3".repeat(64);
        let img = make_image_node("img", 0.0, 0.0, 200.0, 200.0, &hash);
        let (mut app, host, link) = admitted_app("b2_board", vec![img]);
        app.set_viewport(800.0, 600.0, 1.0);
        app.open_link(&link, "Guest");
        let fx = app.take_effects();
        assert_eq!(count(&fx, &ShellEffect::Title { text: "Fixture Board".into() }), 1, "{fx:?}");
        assert!(!fx.iter().any(|e| matches!(e, ShellEffect::Fullscreen { .. })), "{fx:?}");

        // A drag still pans (the core pans for read-only viewers without a forced hand tool).
        let before = app.core.camera();
        app.pointer("down", 1, 700.0, 500.0, 0, 0, "touch", 1);
        app.pointer("move", 1, 650.0, 450.0, 0, 0, "touch", 1);
        app.pointer("up", 1, 650.0, 450.0, 0, 0, "touch", 1);
        assert_ne!(app.core.camera(), before, "drag on a viewer pans");
        app.take_effects();

        // Double tap on the (fitted, centred) image: full-screen image, once, no wake lock.
        let wakes = host.wakes.get();
        app.pointer("down", 1, 400.0, 300.0, 0, 0, "touch", 1);
        app.pointer("up", 1, 400.0, 300.0, 0, 0, "touch", 1);
        app.pointer("down", 1, 400.0, 300.0, 0, 0, "touch", 2);
        app.pointer("up", 1, 400.0, 300.0, 0, 0, "touch", 2);
        let fx = app.take_effects();
        assert_eq!(count(&fx, &ShellEffect::Fullscreen { on: true }), 1, "{fx:?}");
        assert!(!fx.contains(&ShellEffect::WakeLock { on: true }), "a paused still image keeps no wake lock: {fx:?}");
        assert!(host.wakes.get() > wakes, "the shell must be woken");

        app.key("Escape", "Escape", 0, true);
        let fx = app.take_effects();
        assert_eq!(count(&fx, &ShellEffect::Fullscreen { on: false }), 1, "{fx:?}");
    }

    fn resets(frame: &[u8]) -> bool {
        ref_canvas::protocol::decode(frame).unwrap().ops.iter().any(|op| matches!(op, ref_canvas::protocol::Op::Reset))
    }

    #[test]
    fn b3_blob_ready_wakes_the_shell() {
        let hash = "4".repeat(64);
        let img = make_image_node("img", 0.0, 0.0, 200.0, 200.0, &hash);
        let (mut app, host, link) = admitted_app("b3_board", vec![img]);
        app.set_viewport(800.0, 600.0, 1.0);
        app.open_link(&link, "Guest");
        app.take_frames();
        let wakes = host.wakes.get();
        host.blobs.borrow_mut().insert(("b3_board".into(), hash.clone()));
        app.blob_ready("b3_board", &hash);
        let frames = app.take_frames();
        assert!(!frames.is_empty(), "a stored image redraws its item");
        assert!(frames.iter().all(|f| !resets(f)), "and leaves the rest of the board alone");
        assert!(host.wakes.get() > wakes, "blobReady must wake the shell");
    }

    #[test]
    fn s1_title_is_the_app_name_until_access_is_granted() {
        // A board doc without an access record: the guest waits (or is refused) and must not
        // see the board title in the tab.
        let board = Board::from_items("Secret Title", fixtures::board_items(), 1).unwrap();
        let mut files = BTreeMap::new();
        files.insert("boards/w_board/doc.loro".to_owned(), board.snapshot().unwrap());
        let host = Rc::new(TestHost::new());
        let mut app = AppCore::new(
            host,
            ParsedStartOptions {
                node_key: [31; 32],
                files,
                locales: vec!["en-US".into()],
                platform: Platform::Mac,
                touch: false,
                limits: None,
            },
        );
        app.set_viewport(800.0, 600.0, 1.0);
        let owner = ref_sync::node_id_from_key(&[32; 32]);
        app.open_link(&format!("https://miref.e18.us/b/w_board#t={owner}"), "Guest");
        let fx = app.take_effects();
        assert!(
            !fx.iter().any(|e| matches!(e, ShellEffect::Title { text } if text.contains("Secret"))),
            "{fx:?}"
        );
    }

    #[test]
    fn phone_breakpoint_sets_the_compact_layout() {
        let mut app = AppCore::new(
            Rc::new(TestHost::new()),
            ParsedStartOptions {
                node_key: [42; 32],
                files: BTreeMap::new(),
                locales: vec!["en-US".into()],
                platform: Platform::Mac,
                touch: true,
                limits: None,
            },
        );
        assert!(!app.core.compact_layout());
        app.set_viewport(390.0, 844.0, 3.0);
        assert!(app.core.compact_layout(), "portrait phone");
        app.set_viewport(844.0, 390.0, 3.0);
        assert!(app.core.compact_layout(), "phone on its side");
        app.set_viewport(820.0, 1180.0, 2.0);
        assert!(!app.core.compact_layout(), "tablet");
        app.set_viewport(1440.0, 450.0, 2.0);
        assert!(!app.core.compact_layout(), "short desktop window");
        app.set_viewport(599.0, 900.0, 1.0);
        assert!(app.core.compact_layout());
        app.set_viewport(600.0, 900.0, 1.0);
        assert!(!app.core.compact_layout());
    }

    #[test]
    fn labels_are_translated_and_complete() {
        let app = AppCore::new(
            Rc::new(TestHost::new()),
            ParsedStartOptions {
                node_key: [42; 32],
                files: BTreeMap::new(),
                locales: vec!["en-US".into()],
                platform: Platform::Mac,
                touch: false,
                limits: None,
            },
        );
        let labels: BTreeMap<_, _> = app.labels().into_iter().collect();
        assert_eq!(labels.get("close").map(String::as_str), Some("Close"));
        for key in ["noFill", "rgbR", "rgbG", "rgbB", "editText", "appMenu"] {
            assert!(labels.contains_key(key), "missing label {key}");
        }
        assert!(labels.get("slideOf").is_some_and(|t| t.contains("{current}") && t.contains("{total}")));
        assert_eq!(labels.get("textEditor").map(String::as_str), Some("Edit text"));
        assert!(labels.values().all(|t| !t.is_empty()));
    }

    #[test]
    fn s4_core_media_effect_reaches_the_shell() {
        let mut app = AppCore::new(
            Rc::new(TestHost::new()),
            ParsedStartOptions {
                node_key: [41; 32],
                files: BTreeMap::new(),
                locales: vec!["en-US".into()],
                platform: Platform::Mac,
                touch: false,
                limits: None,
            },
        );
        app.apply_effects(
            vec![Effect::Media {
                id: "v1".into(),
                playing: true,
                time: 0.0,
                seek: Some(1.5),
                looping: true,
                muted: true,
                volume: 1.0,
                speed: 1.0,
            }],
            false,
        );
        let fx = app.take_effects();
        assert!(
            fx.iter().any(|e| matches!(e, ShellEffect::Media { id, asset: None, seek: Some(_), .. } if id == "v1")),
            "{fx:?}"
        );
        assert_eq!(app.dropped_effects(), 0);
    }

    // ------------------------------------------------------------------ E9: editing glue

    fn make_note_node(id: &str, x: f64, y: f64, text: &str) -> ref_editor::Node {
        let mut node = make_image_node(id, x, y, 200.0, 120.0, "");
        node.kind = ref_editor::Kind::Note;
        node.asset = None;
        node.text = text.into();
        node
    }

    fn png_bytes(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbaImage::from_fn(w, h, |x, y| image::Rgba([(x * 255 / w) as u8, (y * 255 / h) as u8, 90, 255]));
        let mut out = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(img).write_to(&mut out, image::ImageFormat::Png).expect("png");
        out.into_inner()
    }

    /// An app opened on a board where this device's guest role is `role`, with a 1280x800 viewport.
    fn app_with_role(board_id: &str, items: Vec<ref_editor::Node>, role: Role, touch: bool) -> (AppCore, Rc<TestHost>) {
        let (owner_key, me_key) = ([31u8; 32], [32u8; 32]);
        let (files, link) = seed_with_role(board_id, &owner_key, &me_key, items, role);
        let host = Rc::new(TestHost::new());
        let opts = ParsedStartOptions {
            node_key: me_key,
            files,
            locales: vec!["en-US".into()],
            platform: Platform::Mac,
            touch,
            limits: None,
        };
        let mut app = AppCore::new(host.clone(), opts);
        app.set_viewport(1280.0, 800.0, 2.0);
        app.open_link(&link, "Ada");
        assert!(app.core.board_visible(), "fixture board must open");
        (app, host)
    }

    fn item_pos(app: &AppCore, id: &str) -> [f64; 2] {
        let item = app.core.board().and_then(|b| b.get(id)).expect("item");
        [item.x, item.y]
    }

    #[test]
    fn adjust_web_editor_analyzes_the_selected_blob() {
        let hash = "a".repeat(64);
        let image = make_image_node("img", 0., 0., 200., 200., &hash);
        let (mut app, _host) = app_with_role("adjust_histogram", vec![image], Role::Editor, false);
        let [x, y] = screen_center(&app, "img");
        app.pointer("down", 1, x, y, 0, 0, "mouse", 1);
        app.pointer("up", 1, x, y, 0, 0, "mouse", 1);
        app.ui("selection", "sel:adjust", UiValue::Click);
        let source = app.core.pending_adjust_histogram().expect("open panel needs source");
        assert_eq!(source.asset, hash);
        assert!(app.core.supply_adjust_histogram(source, &png_bytes(12, 12)));
        assert!(app.core.pending_adjust_histogram().is_none());
        app.ui("selection", "sel:adjust:auto", UiValue::Click);
        let adjust = app.core.board().unwrap().committed("img").unwrap().adjust.unwrap();
        assert!(adjust.levels_black > 0.0 && adjust.levels_white < 1.0);
    }

    #[test]
    fn adjust_histogram_failed_read_retries_only_a_different_pending_selection() {
        let source = |asset: &str| ref_core::color::AdjustHistogramSource { asset: asset.into(), crop: None };
        let (a, b) = (source(&"a".repeat(64)), source(&"b".repeat(64)));
        // Image A's blob returned None while the user switched to B: B is still pending, so read it.
        assert!(adjust_read_needs_retry(Some(&b), &a));
        // The same source failed: retrying would loop forever on a missing blob.
        assert!(!adjust_read_needs_retry(Some(&a), &a));
        // The popover closed or nothing else is pending.
        assert!(!adjust_read_needs_retry(None, &a));
    }

    #[test]
    fn adjust_web_eyedropper_ignores_a_stale_read_and_applies_the_latest() {
        let image = make_image_node("img", 0., 0., 200., 200., &"b".repeat(64));
        let (mut app, _host) = app_with_role("adjust_picker", vec![image], Role::Editor, false);
        let [x, y] = screen_center(&app, "img");
        let click = |app: &mut AppCore, id| {
            app.pointer("down", id, x, y, 0, 0, "mouse", 1);
            app.pointer("up", id, x, y, 0, 0, "mouse", 1);
        };
        click(&mut app, 1);
        app.ui("selection", "sel:adjust", UiValue::Click);
        app.ui("selection", "sel:adjust:eyedropper", UiValue::Click);
        let request = app.take_effects().into_iter().find_map(|effect| match effect {
            ShellEffect::PickScreenColor { request } => Some(request),
            _ => None,
        }).expect("system picker request");
        app.screen_color(request, None, false);
        click(&mut app, 2);
        let stale = app.pending_adjust_pick.take().expect("first pixel read");
        click(&mut app, 3);
        let latest = app.pending_adjust_pick.take().expect("latest pixel read");
        let bytes = png_bytes(1, 1);
        app.finish_adjust_pick(stale, &bytes);
        assert!(!app.core.board().unwrap().can_undo());
        app.finish_adjust_pick(latest, &bytes);
        let adjust = app.core.board().unwrap().committed("img").unwrap().adjust.unwrap();
        assert_eq!((adjust.temperature, adjust.tint), ref_core::color::white_balance_from_sample(0, 0, 90));
        assert_eq!(app.core.tool(), ref_core::tool::Tool::Select);
    }

    #[test]
    fn screen_color_result_waits_for_a_busy_app() {
        use std::future::Future;
        use std::task::{Context, Poll, Waker};

        for color in [Some("#abcdef"), None] {
            let (mut app, _) = app_with_role("screen_picker", vec![], Role::Editor, false);
            app.dispatch_event(Event::Run(Action::Tool(ref_core::tool::Tool::Eyedropper)));
            let request = app.take_effects().into_iter().find_map(|e| match e {
                ShellEffect::PickScreenColor { request } => Some(request),
                _ => None,
            }).expect("picker request");
            let app = Rc::new(RefCell::new(app));
            let busy = app.borrow_mut();
            let task = deliver_screen_color(Rc::downgrade(&app), request, color.map(str::to_owned), true);
            drop(busy);
            let mut task = std::pin::pin!(task);
            assert!(matches!(task.as_mut().poll(&mut Context::from_waker(Waker::noop())), Poll::Ready(Some(_))));
            if color.is_some() {
                assert!(app.borrow_mut().take_effects().iter().any(|e| matches!(e, ShellEffect::Copy { text } if text == "#abcdef")));
            } else {
                assert_eq!(app.borrow().core.tool(), ref_core::tool::Tool::Select);
            }
        }
    }

    /// Screen centre of an item under the current camera.
    fn screen_center(app: &AppCore, id: &str) -> [f64; 2] {
        let item = app.core.board().and_then(|b| b.get(id)).expect("item");
        app.core.camera().to_screen([item.x + item.width / 2.0, item.y + item.height / 2.0])
    }

    fn frames_touch_item(frames: &[Vec<u8>]) -> bool {
        frames.iter().any(|bytes| {
            ref_canvas::protocol::decode(bytes).is_ok_and(|f| {
                f.ops.iter().any(|op| matches!(op, ref_canvas::protocol::Op::Node(n) if n.parent == ref_scene::board::WORLD))
            })
        })
    }

    #[test]
    fn send_now_sends_an_edit_without_waiting_for_the_tick_and_never_echoes_remote_edits() {
        let items = vec![make_image_node("img", 0.0, 0.0, 400.0, 300.0, &"a".repeat(64))];
        let drag = |app: &mut AppCore, dx: f64| {
            let at = screen_center(app, "img");
            app.pointer("down", 1, at[0], at[1], 0, 0, "mouse", 1);
            app.pointer("move", 1, at[0] + dx, at[1], 0, 0, "mouse", 1);
            app.pointer("up", 1, at[0] + dx, at[1], 0, 0, "mouse", 1);
        };
        for role in [Role::Editor, Role::Viewer] {
            let (mut app, _host) = app_with_role("send_now_board", items.clone(), role, false);
            let base = app.sync.queued_docs();
            assert_eq!(app.send_now(500.0), 0.0, "nothing changed yet");
            assert_eq!(app.sync.queued_docs(), base);
            drag(&mut app, 60.0);
            assert_eq!(app.send_now(1000.0), 0.0);
            assert_eq!(app.sync.queued_docs(), base + usize::from(role == Role::Editor), "sent at once for {role:?}");
            if role == Role::Viewer {
                continue;
            }
            // A second edit 10 ms later waits out the 50 ms gap, then goes out.
            // Release must hold the live preview during the gap and emit Doc BEFORE idle Presence.
            let at = screen_center(&app, "img");
            app.pointer("down", 1, at[0], at[1], 0, 0, "mouse", 1);
            app.pointer("move", 1, at[0] + 60.0, at[1], 0, 0, "mouse", 1);
            let before_up = app.sync.queued_out().len();
            app.pointer("up", 1, at[0] + 60.0, at[1], 0, 0, "mouse", 1);
            let after_up = &app.sync.queued_out()[before_up..];
            assert!(
                !after_up.iter().any(|o| matches!(o, net::Out::Presence { presence, .. } if presence.live.is_empty())),
                "pointer-up during send gap must not emit idle Presence before Doc"
            );
            let wait = app.send_now(1010.0);
            assert!(wait > 0.0 && wait <= SEND_GAP_MS, "wait {wait}");
            assert_eq!(app.sync.queued_docs(), base + 1);
            let before_flush = app.sync.queued_out().len();
            assert_eq!(app.send_now(1010.0 + wait), 0.0);
            assert_eq!(app.sync.queued_docs(), base + 2);
            let flushed = &app.sync.queued_out()[before_flush..];
            let doc_idx = flushed.iter().position(|o| matches!(o, net::Out::Doc { .. })).expect("Doc flushed");
            let idle_idx = flushed
                .iter()
                .position(|o| matches!(o, net::Out::Presence { presence, .. } if presence.live.is_empty()))
                .expect("idle Presence emitted after Doc");
            assert!(doc_idx < idle_idx, "Doc must precede idle Presence clear");
            // A remote edit changes the board too, but is never sent back.
            let mut peer = Board::from_snapshot(&app.core.board().unwrap().snapshot().unwrap(), 99).unwrap();
            peer.commit(ref_editor::Command::Put { items: vec![make_note_node("remote", 900.0, 0.0, "hi")] }).unwrap();
            let owner = ref_sync::node_id_from_key(&[31u8; 32]);
            app.dispatch_event(Event::Net(net::In::DocUpdate { board: "send_now_board".into(), node: owner, bytes: peer.snapshot().unwrap() }));
            assert!(app.core.board().unwrap().get("remote").is_some());
            assert_eq!(app.send_now(5000.0), 0.0);
            assert_eq!(app.sync.queued_docs(), base + 2, "remote edit echoed");
        }
    }

    #[test]
    fn e9_a_editor_gets_the_dock_moves_items_and_sends_the_doc_viewer_does_not() {
        let items = vec![make_image_node("img", 0.0, 0.0, 400.0, 300.0, &"a".repeat(64))];
        for role in [Role::Editor, Role::Viewer] {
            let editor = role == Role::Editor;
            let (mut app, _host) = app_with_role("e9_board_a", items.clone(), role, false);
            assert_eq!(app.panels().contains(&"dock"), editor, "dock for {role:?}");
            assert_eq!(app.core.capabilities(), if editor { Capabilities::web_editor() } else { Capabilities::viewer() });
            assert_eq!(app.sync.can_write(), editor);
            app.take_frames();
            let at = screen_center(&app, "img");
            let before = item_pos(&app, "img");
            app.pointer("down", 1, at[0], at[1], 0, 0, "mouse", 1);
            app.pointer("move", 1, at[0] + 40.0, at[1] + 30.0, 0, 0, "mouse", 1);
            app.pointer("move", 1, at[0] + 80.0, at[1] + 60.0, 0, 0, "mouse", 1);
            app.pointer("up", 1, at[0] + 80.0, at[1] + 60.0, 0, 0, "mouse", 1);
            let frames = app.take_frames();
            assert_eq!(frames_touch_item(&frames), editor, "items frame for {role:?}");
            assert_eq!(item_pos(&app, "img") != before, editor, "item moved for {role:?}");
            app.tick(0.0);
            assert_eq!(app.sync.queued_docs(), usize::from(editor), "Doc for the bridge for {role:?}");
        }
    }

    #[test]
    fn e9_b_cancel_during_a_move_reverts_and_keeps_the_version() {
        let items = vec![make_image_node("img", 0.0, 0.0, 400.0, 300.0, &"a".repeat(64))];
        let (mut app, _host) = app_with_role("e9_board_b", items, Role::Editor, false);
        let version = app.core.board().unwrap().version();
        let before = item_pos(&app, "img");
        let at = screen_center(&app, "img");
        app.pointer("down", 1, at[0], at[1], 0, 0, "mouse", 1);
        app.pointer("move", 1, at[0] + 90.0, at[1] + 50.0, 0, 0, "mouse", 1);
        app.pointer("cancel", 1, at[0] + 90.0, at[1] + 50.0, 0, 0, "mouse", 0);
        assert_eq!(app.core.board().unwrap().version(), version);
        assert_eq!(item_pos(&app, "img"), before);
    }

    #[test]
    fn e9_c_a_dropped_png_after_prime_adds_one_item_through_blob_put_only() {
        let (mut app, host) = app_with_role("e9_board_c", vec![], Role::Editor, false);
        let png = png_bytes(64, 48);
        let media = prepare_media(&png).unwrap();
        app.prime_media(&media.hash, media.dhash);
        let memory_before = app.store_state.borrow().bytes_in_memory();
        let decodes = ref_core::dedup::dhash_decode_count();
        app.drop(WebDrop {
            files: vec![("photo.png".into(), png.clone())],
            at: Some([300.0, 200.0]),
            ..WebDrop::default()
        });
        let items = app.core.board().unwrap().items();
        assert_eq!(items.len(), 1, "one item added");
        assert_eq!(items[0].asset.as_deref(), Some(media.hash.as_str()));
        assert_eq!(*host.puts.borrow(), vec![("e9_board_c".to_owned(), media.hash.clone(), png.len())]);
        assert_eq!(ref_core::dedup::dhash_decode_count(), decodes, "primed dhash: no decode on the main thread");
        let memory_after = app.store_state.borrow().bytes_in_memory();
        assert!(memory_after < memory_before + png.len(), "blob bytes must not stay in wasm memory");
        assert!(!app.store_state.borrow().has_blob_in_memory("e9_board_c", &media.hash));
        assert!(app.pending().uploads.is_empty() || app.pending().uploads == vec![media.hash.clone()]);
    }

    #[test]
    fn pf1_prepared_drop_skips_bytes_copy_rehash_and_blob_put_when_already_stored() {
        let (mut app, host) = app_with_role("pf1_board", vec![], Role::Editor, true);
        let png = png_bytes(80, 60);
        let media = prepare_media(&png).unwrap();
        // Simulate media worker having already persisted the blob in IndexedDB.
        host.blobs.borrow_mut().insert(("pf1_board".to_owned(), media.hash.clone()));
        let decodes = ref_core::dedup::dhash_decode_count();
        app.drop(WebDrop {
            prepared_files: vec![(
                "photo.png".into(),
                ref_core::library::PrimedMedia {
                    hash: media.hash.clone(),
                    mime: media.mime.clone(),
                    width: media.width,
                    height: media.height,
                    size: png.len() as u64,
                    dhash: media.dhash, animated: false
                },
            )],
            at: Some([300.0, 200.0]),
            ..WebDrop::default()
        });
        let items = app.core.board().unwrap().items();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].asset.as_deref(), Some(media.hash.as_str()));
        assert_eq!((items[0].width, items[0].height), (80.0, 60.0));
        assert!(host.puts.borrow().is_empty(), "already-stored blob must not be re-written via blobPut");
        assert_eq!(ref_core::dedup::dhash_decode_count(), decodes, "no decode on the main thread");
        assert!(app.store_state.borrow().is_own_blob("pf1_board", &media.hash), "phone ServeScope::Own tracks own blob");
    }

    #[test]
    fn a_prepared_fetch_reply_places_the_stored_original_without_its_bytes() {
        let (mut app, host) = app_with_role("pf2_board", vec![], Role::Editor, true);
        let png = png_bytes(64, 48);
        let media = prepare_media(&png).unwrap();
        host.blobs.borrow_mut().insert(("pf2_board".to_owned(), media.hash.clone()));
        app.drop(WebDrop { urls: vec!["https://example.com/original.png".into()], ..WebDrop::default() });
        let purpose = app.take_effects().into_iter().find_map(|e| match e {
            ShellEffect::Fetch { purpose, .. } => Some(purpose),
            _ => None,
        }).expect("the URL is fetched");
        app.file_prepared(&purpose, "original.png", ref_core::library::PrimedMedia {
            hash: media.hash.clone(), mime: media.mime.clone(), width: media.width, height: media.height,
            size: png.len() as u64, dhash: media.dhash, animated: false
        });
        let items = app.core.board().unwrap().items();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].asset.as_deref(), Some(media.hash.as_str()));
        assert!(host.puts.borrow().is_empty(), "the stored original is not written again");
        assert!(app.store_state.borrow().is_own_blob("pf2_board", &media.hash));
    }

    #[test]
    fn e9_d_double_click_on_a_note_edits_its_text_through_the_text_area() {
        let items = vec![make_note_node("note", 0.0, 0.0, "hi")];
        let (mut app, _host) = app_with_role("e9_board_d", items, Role::Editor, false);
        app.take_effects();
        let at = screen_center(&app, "note");
        for clicks in [1, 2] {
            app.pointer("down", 1, at[0], at[1], 0, 0, "mouse", clicks);
            app.pointer("up", 1, at[0], at[1], 0, 0, "mouse", clicks);
        }
        let fx = app.take_effects();
        assert!(
            fx.iter().any(|e| matches!(e, ShellEffect::BeginEdit { id, text, .. } if id == "note" && text == "hi")),
            "beginEdit expected, got {fx:?}"
        );
        assert_eq!(app.editing(), Some("note"));
        app.text_input("abc");
        assert_eq!(app.core.board().unwrap().get("note").unwrap().text, "abc");
        app.text_selection(3, 3);
        assert_eq!(app.core.text_selection(), Some(3..3));
        assert!(!app.take_effects().iter().any(|e| matches!(e, ShellEffect::TextSelection { .. })), "no echo");
        app.text_blur();
        assert_eq!(app.editing(), None);
        assert!(app.core.text_selection().is_none());
    }

    #[test]
    fn re5_backward_selection_from_the_text_area_reaches_the_core() {
        let items = vec![make_note_node("note", 0.0, 0.0, "hello world")];
        let (mut app, _host) = app_with_role("re5_board_sel", items, Role::Editor, false);
        app.take_effects();
        let at = screen_center(&app, "note");
        for clicks in [1, 2] {
            app.pointer("down", 1, at[0], at[1], 0, 0, "mouse", clicks);
            app.pointer("up", 1, at[0], at[1], 0, 0, "mouse", clicks);
        }
        app.take_effects();
        app.text_input("hello world!");
        // Anchor first: the text area selected backward from 12 to 9.
        app.text_selection(12, 9);
        assert_eq!(app.core.text_selection(), Some(9..12));
        assert!(app.core.text_selection_backward(), "backward direction must reach the core");
        // Same range, now forward: only the direction changes.
        app.text_selection(9, 12);
        assert_eq!(app.core.text_selection(), Some(9..12));
        assert!(!app.core.text_selection_backward());
    }

    #[test]
    fn e9_e_overlay_during_a_drag_holds_a_guide_or_the_xy_label() {
        let items = vec![
            make_image_node("img", 0.0, 0.0, 400.0, 300.0, &"a".repeat(64)),
            make_image_node("other", 600.0, 0.0, 400.0, 300.0, &"b".repeat(64)),
        ];
        let (mut app, _host) = app_with_role("e9_board_e", items, Role::Editor, false);
        let at = screen_center(&app, "img");
        app.pointer("down", 1, at[0], at[1], 0, 0, "mouse", 1);
        app.pointer("move", 1, at[0] + 30.0, at[1] + 2.0, 0, 0, "mouse", 1);
        app.pointer("move", 1, at[0] + 60.0, at[1] + 3.0, 0, 0, "mouse", 1);
        let json = app.overlay_json().expect("overlay during a drag");
        let parsed: serde_json::Value = serde_json::from_str(&json).expect("overlay JSON");
        let parts = parsed["parts"].as_array().expect("parts");
        assert!(
            parts.iter().any(|p| p["kind"] == "line" || (p["kind"] == "label" && p["style"] == "hud")),
            "guide or X/Y label expected: {json}"
        );
        app.pointer("up", 1, at[0] + 60.0, at[1] + 3.0, 0, 0, "mouse", 1);
    }

    #[test]
    fn e9_f_prepare_media_matches_the_core() {
        let png = png_bytes(64, 48);
        let media = prepare_media(&png).unwrap();
        let host: Rc<dyn HostPort> = Rc::new(TestHost::new());
        let mut core = Core::new(Box::new(MemStore::new(Rc::new(RefCell::new(StoreState::default())), host)), 1);
        let asset = ref_core::library::store_blob(&mut core, "photo.png", &png).expect("store_blob");
        assert_eq!(media.hash, asset.id);
        assert_eq!(media.mime, asset.mime);
        assert_eq!([media.width, media.height], [asset.width, asset.height]);
        assert_eq!([media.width, media.height], [64.0, 48.0]);
        let decoded = image::load_from_memory(&png).expect("decode");
        assert_eq!(media.dhash, ref_core::dedup::dhash_image(&decoded));
        assert!(media.dhash.is_some());
        // A truncated header is not prepared (the core refuses it), never a 512 × 512 guess.
        assert_eq!(prepare_media(&png[..12]), None);
    }

    #[test]
    fn e9_g_flush_writes_the_snapshot_through_store_write() {
        let items = vec![make_image_node("img", 0.0, 0.0, 400.0, 300.0, &"a".repeat(64))];
        let (mut app, host) = app_with_role("e9_board_g", items, Role::Editor, false);
        let at = screen_center(&app, "img");
        app.pointer("down", 1, at[0], at[1], 0, 0, "mouse", 1);
        app.pointer("move", 1, at[0] + 50.0, at[1] + 50.0, 0, 0, "mouse", 1);
        app.pointer("up", 1, at[0] + 50.0, at[1] + 50.0, 0, 0, "mouse", 1);
        host.writes.borrow_mut().clear();
        app.flush();
        assert!(
            host.writes.borrow().iter().any(|(n, b)| n == "boards/e9_board_g/doc.loro" && b.is_some()),
            "flush must write the snapshot: {:?}",
            host.writes.borrow().iter().map(|(n, _)| n.clone()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn e9_touch_editor_serves_only_own_blobs_and_pick_file_is_multiple_for_media() {
        let items = vec![make_image_node("img", 0.0, 0.0, 400.0, 300.0, &"a".repeat(64))];
        let (mut app, _host) = app_with_role("e9_board_s", items, Role::Editor, true);
        app.store_state.borrow_mut().mark_own_for_test("e9_board_s", &"c".repeat(64));
        let have = net::Out::HaveBlobs { board: "e9_board_s".into(), hashes: vec!["a".repeat(64), "c".repeat(64)] };
        assert!(app.handle_net_out(have).is_none());
        let queued = app.sync.queued_haves();
        assert_eq!(queued, vec!["c".repeat(64)], "a phone announces only what it added");
        app.apply_effects(vec![Effect::PickFile { purpose: "add-media".into(), extensions: vec![] }], false);
        app.apply_effects(vec![Effect::PickFile { purpose: "replace".into(), extensions: vec![] }], false);
        let picks: Vec<bool> = app
            .take_effects()
            .into_iter()
            .filter_map(|e| match e { ShellEffect::PickFile { multiple, .. } => Some(multiple), _ => None })
            .collect();
        assert_eq!(picks, vec![true, false]);
    }

    fn signed_access_msg(
        board_id: &str,
        owner_key: &[u8; 32],
        guest_key: &[u8; 32],
        rev: u64,
        guest_role: Option<Role>,
    ) -> Vec<u8> {
        let owner_node = ref_sync::node_id_from_key(owner_key);
        let guest_node = ref_sync::node_id_from_key(guest_key);
        let guests = guest_role
            .map(|role| {
                vec![Guest {
                    node: guest_node,
                    name: "Viewer".into(),
                    role,
                    link: "link1".into(),
                    expires_ms: None,
                }]
            })
            .unwrap_or_default();
        let body = AccessBody {
            board: board_id.to_owned(),
            owner_node: owner_node.clone(),
            rev,
            members: vec![Member {
                email: "owner@example.com".into(),
                name: "Owner".into(),
                role: Role::Owner,
                nodes: vec![owner_node.clone()],
                picture: String::new(),
                expires_ms: None,
                sub: String::new(),
            }],
            signer: owner_node,
            recovery: vec![],
            pending_owner: String::new(),
            links: vec![],
            guests,
            domains: vec![],
            at_ms: None,
        };
        let mut sign_msg = b"miref-board-access-v1\0".to_vec();
        sign_msg.extend(serde_json::to_vec(&body).unwrap());
        let signature = ref_sync::sign_with_key(owner_key, &sign_msg);
        let signed = SignedAccess { body, signature };
        serde_json::to_vec(&serde_json::json!({ "record": signed })).unwrap()
    }

    #[test]
    fn re3_1_end_edit_emitted_once_on_demotion_delete_lock_board_gone_and_core_end() {
        let (owner_key, me_key) = ([31u8; 32], [32u8; 32]);
        let owner_node = ref_sync::node_id_from_key(&owner_key);

        // 1a. Normal core Effect::EndEdit (Escape) emits ShellEffect::EndEdit exactly once (no duplicate).
        let items = vec![make_note_node("note1", 0.0, 0.0, "hello")];
        let (mut app, _host) = app_with_role("re3_1a", items, Role::Editor, false);
        app.take_effects();
        let at = screen_center(&app, "note1");
        for clicks in [1, 2] {
            app.pointer("down", 1, at[0], at[1], 0, 0, "mouse", clicks);
            app.pointer("up", 1, at[0], at[1], 0, 0, "mouse", clicks);
        }
        assert_eq!(app.editing(), Some("note1"));
        app.take_effects();
        app.text_key("Escape", "Escape", 0);
        let fx = app.take_effects();
        assert_eq!(app.editing(), None);
        assert_eq!(count(&fx, &ShellEffect::EndEdit), 1, "expected single EndEdit: {fx:?}");

        // 1b. Role demotion from Editor to Viewer while editing emits ShellEffect::EndEdit once.
        for clicks in [1, 2] {
            app.pointer("down", 1, at[0], at[1], 0, 0, "mouse", clicks);
            app.pointer("up", 1, at[0], at[1], 0, 0, "mouse", clicks);
        }
        assert_eq!(app.editing(), Some("note1"));
        app.take_effects();
        let demote = signed_access_msg("re3_1a", &owner_key, &me_key, 2, Some(Role::Viewer));
        app.dispatch_event(Event::Net(net::In::Access {
            board: "re3_1a".into(),
            node: owner_node.clone(),
            bytes: demote,
        }));
        let fx = app.take_effects();
        assert_eq!(app.editing(), None);
        assert!(app.core.text_selection().is_none());
        assert_eq!(count(&fx, &ShellEffect::EndEdit), 1, "demotion must emit EndEdit once: {fx:?}");

        // 1c. Remote DocUpdate locking the edited item emits ShellEffect::EndEdit once.
        let note_a = make_note_node("noteA", 0.0, 0.0, "hello");
        let note_b = make_note_node("noteB", 300.0, 0.0, "world");
        let (mut app, _host) = app_with_role("re3_1c", vec![note_a.clone(), note_b.clone()], Role::Editor, false);
        let at_a = screen_center(&app, "noteA");
        for clicks in [1, 2] {
            app.pointer("down", 1, at_a[0], at_a[1], 0, 0, "mouse", clicks);
            app.pointer("up", 1, at_a[0], at_a[1], 0, 0, "mouse", clicks);
        }
        assert_eq!(app.editing(), Some("noteA"));
        app.take_effects();
        let mut peer_board = Board::from_snapshot(&app.core.board().unwrap().snapshot().unwrap(), 99).unwrap();
        let mut locked_a = note_a.clone();
        locked_a.locked = true;
        peer_board.commit(ref_editor::Command::Put { items: vec![locked_a] }).unwrap();
        app.dispatch_event(Event::Net(net::In::DocUpdate {
            board: "re3_1c".into(),
            node: owner_node.clone(),
            bytes: peer_board.snapshot().unwrap(),
        }));
        let fx = app.take_effects();
        assert_eq!(app.editing(), None);
        assert_eq!(count(&fx, &ShellEffect::EndEdit), 1, "locking edited item must emit EndEdit once: {fx:?}");

        // 1d. Remote DocUpdate deleting the edited item emits ShellEffect::EndEdit once.
        let at_b = screen_center(&app, "noteB");
        for clicks in [1, 2] {
            app.pointer("down", 1, at_b[0], at_b[1], 0, 0, "mouse", clicks);
            app.pointer("up", 1, at_b[0], at_b[1], 0, 0, "mouse", clicks);
        }
        assert_eq!(app.editing(), Some("noteB"));
        app.take_effects();
        peer_board.commit(ref_editor::Command::Delete { ids: vec!["noteB".into()] }).unwrap();
        app.dispatch_event(Event::Net(net::In::DocUpdate {
            board: "re3_1c".into(),
            node: owner_node.clone(),
            bytes: peer_board.snapshot().unwrap(),
        }));
        let fx = app.take_effects();
        assert_eq!(app.editing(), None);
        assert_eq!(count(&fx, &ShellEffect::EndEdit), 1, "deleting edited item must emit EndEdit once: {fx:?}");

        // 1e. Access removal (board disappears while editing) emits ShellEffect::EndEdit once.
        let (mut app, _host) =
            app_with_role("re3_1e", vec![make_note_node("note1", 0.0, 0.0, "bye")], Role::Editor, false);
        let at = screen_center(&app, "note1");
        for clicks in [1, 2] {
            app.pointer("down", 1, at[0], at[1], 0, 0, "mouse", clicks);
            app.pointer("up", 1, at[0], at[1], 0, 0, "mouse", clicks);
        }
        assert_eq!(app.editing(), Some("note1"));
        app.take_effects();
        let kick = signed_access_msg("re3_1e", &owner_key, &me_key, 2, None);
        app.dispatch_event(Event::Net(net::In::Access {
            board: "re3_1e".into(),
            node: owner_node,
            bytes: kick,
        }));
        let fx = app.take_effects();
        assert!(!app.core.board_visible());
        assert_eq!(app.editing(), None);
        assert_eq!(count(&fx, &ShellEffect::EndEdit), 1, "board going away must emit EndEdit once: {fx:?}");
    }

    #[test]
    fn re3_2_demotion_resets_hand_tool_selection_marquee_and_restores_viewer_double_click() {
        let (owner_key, me_key) = ([31u8; 32], [32u8; 32]);
        let owner_node = ref_sync::node_id_from_key(&owner_key);
        let items = vec![make_image_node("img", 0.0, 0.0, 400.0, 300.0, &"a".repeat(64))];
        let (mut app, _host) = app_with_role("re3_2", items, Role::Editor, false);
        let clean_snap = app.core.board().unwrap().snapshot().unwrap();

        // Select the image, switch to Hand tool, open context popover, and start a marquee preview.
        let at = screen_center(&app, "img");
        app.pointer("down", 1, at[0], at[1], 0, 0, "mouse", 1);
        app.pointer("up", 1, at[0], at[1], 0, 0, "mouse", 1);
        assert_eq!(app.core.selection(), ["img"]);
        app.ui("dock", "dock:hand", UiValue::Click);
        assert_eq!(app.core.tool(), ref_core::tool::Tool::Hand);
        app.ui("contextMenu", "ctx:open:10,10", UiValue::Click);
        assert!(app.core.popover_id().is_some());
        app.scene.marquee = Some([0.0, 0.0, 100.0, 100.0]);
        app.take_effects();

        // Demote to Viewer via signed access update.
        let demote = signed_access_msg("re3_2", &owner_key, &me_key, 2, Some(Role::Viewer));
        app.dispatch_event(Event::Net(net::In::Access {
            board: "re3_2".into(),
            node: owner_node.clone(),
            bytes: demote,
        }));
        assert_eq!(app.core.capabilities(), Capabilities::viewer());
        assert_eq!(app.core.tool(), ref_core::tool::Tool::Select);
        assert!(app.core.selection().is_empty());
        assert!(app.core.popover_id().is_none());
        assert!(app.scene.marquee.is_none());
        assert!(!app.core.ui_state(false, false).popover_open);

        // Owner sends the fresh viewer snapshot after re-join; double-click opens full-screen media.
        app.dispatch_event(Event::Net(net::In::DocUpdate {
            board: "re3_2".into(),
            node: owner_node,
            bytes: clean_snap,
        }));
        app.take_effects();

        let at = screen_center(&app, "img");
        for clicks in [1, 2] {
            app.pointer("down", 1, at[0], at[1], 0, 0, "mouse", clicks);
            app.pointer("up", 1, at[0], at[1], 0, 0, "mouse", clicks);
        }
        let fx = app.take_effects();
        assert!(
            fx.contains(&ShellEffect::Fullscreen { on: true }),
            "viewer double-click must open full-screen media after demotion: {fx:?}"
        );
    }

    #[test]
    fn re3_4_begin_edit_does_not_leak_selection_and_text_selection_carries_backward_direction() {
        let note_a = make_note_node("noteA", 0.0, 0.0, "first line\nsecond line");
        let note_b = make_note_node("noteB", 300.0, 0.0, "hi");
        let (mut app, _host) = app_with_role("re3_4", vec![note_a, note_b], Role::Editor, false);
        app.take_effects();

        // Begin editing noteA (22 chars, caret at 22..22).
        let at_a = screen_center(&app, "noteA");
        for clicks in [1, 2] {
            app.pointer("down", 1, at_a[0], at_a[1], 0, 0, "mouse", clicks);
            app.pointer("up", 1, at_a[0], at_a[1], 0, 0, "mouse", clicks);
        }
        assert_eq!(app.editing(), Some("noteA"));
        assert_eq!(app.core.text_selection(), Some(22..22));
        app.take_effects();

        // Shift+Up extends the selection backward: ShellEffect::TextSelection must carry start > end.
        assert!(app.text_key("ArrowUp", "ArrowUp", u32::from(ref_core::nav::SHIFT)));
        assert!(app.core.text_selection_backward(), "Shift+Up from end must produce backward selection");
        let fx = app.take_effects();
        let backward_sel = fx.iter().find_map(|e| match e {
            ShellEffect::TextSelection { start, end } => Some((*start, *end)),
            _ => None,
        });
        let (start, end) = backward_sel.expect("expected TextSelection effect after Shift+Up");
        assert!(start > end, "backward selection must send anchor first (start > end), got {start}..{end}");

        // Reporting a backward selection from the shell must not echo a forward TextSelection back.
        app.text_selection(10, 4);
        assert!(
            !app.take_effects().iter().any(|e| matches!(e, ShellEffect::TextSelection { .. })),
            "shell-reported backward selection must not echo back"
        );

        // Switching directly to noteB ("hi", 2 chars) must not copy noteA's selection range.
        app.apply_effects(vec![Effect::BeginEdit("noteB".into())], false);
        let fx = app.take_effects();
        assert_eq!(count(&fx, &ShellEffect::EndEdit), 1, "switching notes emits EndEdit for noteA: {fx:?}");
        let begin_b = fx.iter().find_map(|e| match e {
            ShellEffect::BeginEdit { id, text, sel_start, sel_end } if id == "noteB" => {
                Some((text.as_str(), *sel_start, *sel_end))
            }
            _ => None,
        });
        assert_eq!(begin_b, Some(("hi", 2, 2)), "noteB must get its own initial selection, not noteA's: {fx:?}");
        assert_eq!(app.core.text_selection(), Some(2..2));
    }

    #[test]
    fn begin_edit_on_a_fresh_note_gives_the_shell_the_whole_placeholder_selected() {
        let mut fresh = make_note_node("fresh", 0.0, 0.0, "Your next idea");
        fresh.text = "Your next idea".into();
        let (mut app, _host) = app_with_role("mf6_ph", vec![fresh], Role::Editor, true);
        app.take_effects();
        app.apply_effects(vec![Effect::BeginEdit("fresh".into())], false);
        let fx = app.take_effects();
        let begin = fx.iter().find_map(|e| match e {
            ShellEffect::BeginEdit { id, text, sel_start, sel_end } if id == "fresh" => {
                Some((text.clone(), *sel_start, *sel_end))
            }
            _ => None,
        });
        assert_eq!(begin, Some(("Your next idea".to_owned(), 0, 14)), "{fx:?}");
        assert_eq!(app.core.text_selection(), Some(0..14));
        // The shell reporting the same selection back must not echo.
        app.text_selection(0, 14);
        assert!(!app.take_effects().iter().any(|e| matches!(e, ShellEffect::TextSelection { .. })));
    }

    #[test]
    fn visible_viewport_shrink_and_multiline_typing_keep_caret_above_keyboard() {
        let note = make_note_node("n1", 0.0, 0.0, "Line 1");
        let (mut app, _host) = app_with_role("mf1_vv", vec![note], Role::Editor, true);
        // Phone layout viewport (390x844), note positioned in the lower half of the screen.
        app.set_viewport(390.0, 844.0, 2.0);
        app.core.set_camera(ref_core::camera::Camera { x: 40.0, y: 560.0, zoom: 1.0, flip_x: false });
        app.take_frames();
        app.take_effects();

        // Start editing the note (caret starts near y ~ 560, below where the keyboard will sit).
        let at = screen_center(&app, "n1");
        for clicks in [1, 2] {
            app.pointer("down", 1, at[0], at[1], 0, 0, "touch", clicks);
            app.pointer("up", 1, at[0], at[1], 0, 0, "touch", clicks);
        }
        assert_eq!(app.editing(), Some("n1"));
        app.take_frames();

        // Simulate iOS Safari keyboard opening: canvas stays 390x844, visual viewport shrinks to 390x340 at y=40.
        app.set_viewport_with_visible(390.0, 844.0, 2.0, Some([0.0, 40.0, 390.0, 340.0]));
        assert_eq!(app.scene.size, [390.0, 844.0], "canvas size stays full while visual viewport shrinks");
        assert!(
            !app.take_frames().is_empty(),
            "shrinking visual viewport must emit a view frame when camera pans"
        );
        let caret = app.core.edit_caret().expect("caret while editing");
        assert!(
            caret[1] >= 40.0 && caret[1] + caret[3] <= 380.0,
            "caret must pan inside shifted visual viewport [40..380]: {caret:?}"
        );

        // Typing several new lines keeps the caret inside the visual viewport [40..380].
        let mut text = String::from("Line 1");
        for i in 2..=12 {
            text.push_str(&format!("\nLine {i}"));
            let len_u16 = text.encode_utf16().count() as u32;
            app.text_input(&text);
            app.text_selection(len_u16, len_u16);
            let c = app.core.edit_caret().expect("caret after newline");
            assert!(
                c[1] >= 40.0 && c[1] + c[3] <= 380.0,
                "caret on line {i} must stay inside visual viewport [40..380]: {c:?}"
            );
        }

        // Starting edit on a note already below the current shrunk visual viewport pans immediately on begin_edit.
        app.text_blur();
        app.core.set_camera(ref_core::camera::Camera { x: 40.0, y: 600.0, zoom: 1.0, flip_x: false });
        app.apply_effects(vec![Effect::BeginEdit("n1".into())], false);
        let c = app.core.edit_caret().expect("caret right after begin_edit");
        assert!(
            c[1] >= 40.0 && c[1] + c[3] <= 380.0,
            "begin_edit must pan caret into current visual viewport [40..380]: {c:?}"
        );
    }

    // ---------------------------------------------------------------- board keeper (K6b)

    /// Native known answer of `node_dh` (seed 0x11 with the node key of seed 0x22); `tests/web.rs` pins the same.
    const DH_KNOWN: &str = "e4f89e666efa723bce776c3df12d9313a2416965d9acc2279388230b8a136262";

    #[test]
    fn web_device_dh_matches_the_native_known_answer() {
        use ref_core::Device;
        let device = WebDevice::new([0x11; 32], Rc::new(TestHost::new()), Rc::new(RefCell::new(String::new())));
        let bob: [u8; 32] = ref_keep::decode_hex_exact(&ref_sync::node_id_from_key(&[0x22; 32])).unwrap();
        assert_eq!(ref_keep::encode_hex(&device.dh(&bob).unwrap()), DH_KNOWN);
        assert_eq!(device.dh(&[0; 32]), None, "a low-order point gives no key");
    }

    fn internet(app: &mut AppCore) {
        app.dispatch_event(Event::Set("syncConnection".into(), ref_core::settings::Value::Text("internet".into())));
    }

    fn bare_app(key: [u8; 32], files: BTreeMap<String, Vec<u8>>) -> AppCore {
        let opts = ParsedStartOptions {
            node_key: key,
            files,
            locales: vec!["en-US".into()],
            platform: Platform::Mac,
            touch: false,
            limits: None,
        };
        AppCore::new(Rc::new(TestHost::new()), opts)
    }

    fn auth_invite_app() -> (AppCore, String) {
        let owner = ref_sync::node_id_from_key(&[41; 32]);
        let mut app = bare_app([42; 32], BTreeMap::new());
        app.configure_auth("web-test".into(), "https://test.example".into());
        app.auth.new_state = || Some("test-state".into());
        internet(&mut app);
        app.open_link(&ref_core::sync::make_link("auth_board", Some(&owner)), "");
        (app, owner)
    }

    #[test]
    fn auth_callback_rejects_mismatched_state_and_replay() {
        let (mut app, _) = auth_invite_app();
        app.ui("share", "share:sign-in", UiValue::Click);
        assert!(!app.auth_callback("#state=other-state&error=access_denied"));
        let response = "#state=test-state&error=access_denied";
        assert!(app.auth_callback(response));
        assert!(!app.auth_callback(response));
    }

    #[test]
    fn cold_member_invite_waits_for_click_and_recovers_after_a_blocked_popup() {
        let (mut app, _) = auth_invite_app();
        let popup = |app: &mut AppCore| app.take_effects().into_iter().find_map(|effect| match effect {
            ShellEffect::AuthSignIn { url } => Some(url),
            _ => None,
        });
        assert!(popup(&mut app).is_none(), "cold boot must wait for a gesture");
        app.ui("share", "share:sign-in", UiValue::Click);
        let url = popup(&mut app).expect("the click opens Google");
        assert!(url.contains("response_type=id_token"));
        assert!(url.contains("redirect_uri=https%3A%2F%2Ftest.example%2Fauth%2Fcallback.html"));
        assert!(url.contains(&format!("nonce={}", ref_core::access::identity_nonce(&app.node_id))));

        app.auth_cancelled();
        assert!(!app.auth_callback("#state=test-state&error=access_denied"));
        app.ui("share", "share:sign-in", UiValue::Click);
        assert!(popup(&mut app).is_some(), "the Share sign-in button is usable again");

        // Closing the opened popup manually leaves auth.busy set; the explicit Cancel button invalidates
        // the pending state, emits AuthCancel, re-enables Sign in, and lets a fresh attempt open.
        let share = app.panel_json("share").expect("share panel");
        assert!(share.contains("\"share:sign-in:cancel\""));
        app.ui("share", "share:sign-in:cancel", UiValue::Click);
        let effects = app.take_effects();
        assert!(effects.contains(&ShellEffect::AuthCancel));
        assert!(!app.auth_callback("#state=test-state&error=access_denied"));
        app.ui("share", "share:sign-in", UiValue::Click);
        assert!(popup(&mut app).is_some(), "Sign in works again after explicit cancel");
    }

    #[test]
    fn verified_web_token_joins_a_workspace_invite_and_signout_removes_the_session() {
        // Synthetic RS256 token for node key [42; 32] and TestHost's fixed clock. Only the public key is stored.
        const TOKEN: &str = "eyJhbGciOiJSUzI1NiIsImtpZCI6InRlc3QifQ.eyJpc3MiOiJodHRwczovL2FjY291bnRzLmdvb2dsZS5jb20iLCJhdWQiOiJ3ZWItdGVzdCIsImlhdCI6OTAwLCJleHAiOjQ1OTksIm5vbmNlIjoiZjIwUkJJdFFjbzdaVnZ0T0EzWUdLMGlnaXVrTkxyd1BxZkFyZlc1RkdDUSIsImVtYWlsIjoicmV2aWV3ZXJAZXhhbXBsZS5jb20iLCJlbWFpbF92ZXJpZmllZCI6dHJ1ZSwibmFtZSI6IlJldmlld2VyIiwic3ViIjoid2ViLXRlc3Qtc3ViIiwiaGQiOiJleGFtcGxlLmNvbSJ9.rttlsn8pBriXwqZwffoRJggQv8AHe1OacXF6mKZqLdvkFN-W19pVdSGfP7zWV8Itd9udBFxkw74pJrJ57ss-inWdDceRgosm9nWQBNsZ2ew_Xvru18ftTWKVpwfViuv5xeh3dCz-XtV5M-LmTyxgM84TBoRT3HkCujnikqNdY8_hcaQ-uMBcvvd8BoClpUz7DGzOhLwLbY0PrBDb0op7Sbu-DDFGXjHhKspB_S_XV6TK3xXBLWg3Vd6r0y_nvhPTRr2TgvcGd6qa2PMeWw-7EV_aLneVTLBvLqZXxmLm7PcFRbDWdcnboN6Lv2F5rYmclo_XBU7OFHA6htgsyf2DcQ";
        const CERTS: &[u8] = br#"{"keys":[{"kid":"test","n":"rz2zTO-A-fQse6LohgD4tO-YKtvJs_eqfoThpAR20-d5ASUFU7Aily1ajdjWbEE0RHMkKqOFmbqlcOvaRZ6UC0cNZ5yup-xSlhKmAHZTRlXpL8faDP_VN5FftkTP7mAt3Iz-_aF7nDn_WYEXjhssvNMOS8ps4cYgqXIpR52dC_PL1ihPzbmzLmxQkasmmy5gM7s3Fayjmi_2dv9Cnkg3tweAfycvxhTlGTQdSPRRp97PbzSjqmhgbfuolKGLY5_FQZQnj9kJ8G0rC_gN_rmk8J1JaQMhn7ifG5yqjRQ-hhuUfsAFmb8giVsw_WRxuIEt6uZ3pmJH6K2qoZApC03nDw","e":"AQAB"}]}"#;
        let (mut app, owner_node) = auth_invite_app();
        app.ui("share", "share:sign-in", UiValue::Click);
        assert!(app.auth_callback(&format!("#state=test-state&id_token={TOKEN}")));
        let purpose = app.take_effects().into_iter().find_map(|effect| match effect {
            ShellEffect::Fetch { url, purpose } if purpose.starts_with(GOOGLE_CERTS)
                && url.ends_with("/oauth2/v3/certs") => Some(purpose),
            _ => None,
        }).expect("unknown signing keys are fetched");
        assert!(app.session_store().read(WEB_SESSION).is_none(), "unverified tokens stay out of the cache");
        app.file(&purpose, "", CERTS.to_vec());
        assert_eq!(ref_core::identity::author_id(&app.core), "google:web-test-sub");
        let nonce = ref_core::access::identity_nonce(&app.node_id);
        assert!(app.cached_auth(&nonce).is_some());
        assert!(app.cached_auth("another-device").is_none());

        let cache = app.session_store().read(WEB_SESSION).unwrap();
        let files = BTreeMap::from([
            (WEB_SESSION.into(), cache),
            ("sync/google-certs.json".into(), CERTS.to_vec()),
        ]);
        let mut restored = bare_app([42; 32], files);
        restored.configure_auth("web-test".into(), "https://test.example".into());
        restored.open_link(&ref_core::sync::make_link("auth_board", Some(&owner_node)), "");
        assert_eq!(ref_core::identity::author_id(&restored.core), "google:web-test-sub");
        assert!(restored.take_effects().iter().all(|effect| !matches!(effect, ShellEffect::AuthSignIn { .. })));

        app.on_sync_event(ref_sync::SyncEvent::PeerSeen { board: "auth_board".into(), node: owner_node });
        let request = app.sync.queued_out().iter().find_map(|out| match out {
            net::Out::Access { bytes, .. } => Some(bytes.clone()),
            _ => None,
        }).expect("the resumed invite sent its verified request");
        let (files, _) = seed_with_role("auth_board", &[41; 32], &[43; 32], vec![], Role::Viewer);
        let mut owner = bare_app([41; 32], files);
        owner.configure_auth("web-test".into(), "https://test.example".into());
        internet(&mut owner);
        owner.open_link(&ref_core::sync::make_link("auth_board", None), "");
        owner.session_store().write("sync/google-certs.json", CERTS).unwrap();
        ref_core::access::set_domain_role(&mut owner.core, "auth_board", "example.com", Some(Role::Commenter)).unwrap();
        owner.on_sync_event(ref_sync::SyncEvent::Access { board: "auth_board".into(), node: app.node_id.clone(), bytes: request });
        assert!(ref_core::access::is_member(&owner.core, "auth_board", &app.node_id));
        assert!(ref_core::access::can_comment(&owner.core, "auth_board", &app.node_id));

        // Invoke Sign out through a web-accessible panel (`app.ui`), not direct `auth::sign_out`.
        assert!(app.panel_json("share").expect("share waiting panel").contains("\"share:sign-out\""));
        app.ui("share", "share:sign-out", UiValue::Click);
        assert!(app.session_store().read(WEB_SESSION).is_none());
        assert!(!ref_core::identity::author_id(&app.core).starts_with("google:"));

        // Opening the next member invite must ask for sign-in rather than reusing the previous user.
        app.take_effects();
        app.open_link(&ref_core::sync::make_link("auth_board_2", Some(&ref_sync::node_id_from_key(&[41; 32]))), "");
        assert!(!ref_core::identity::author_id(&app.core).starts_with("google:"));
        assert!(app.panel_json("share").expect("signed-out share panel").contains("\"share:sign-in\""));
        app.ui("share", "share:sign-in", UiValue::Click);
        assert!(app.take_effects().iter().any(|e| matches!(e, ShellEffect::AuthSignIn { .. })));

        // TopBar sign-out works for signed-in web Commenter/Viewer (no Settings panel), and Settings sign-out works for web Editor.
        for role in [Role::Commenter, Role::Editor] {
            let (mut files, link) = seed_with_role("web_signout_board", &[41; 32], &[42; 32], vec![], role);
            files.insert("sync/google-certs.json".into(), CERTS.to_vec());
            let mut web = bare_app([42; 32], files);
            web.set_viewport(1280.0, 800.0, 2.0);
            web.configure_auth("web-test".into(), "https://test.example".into());
            web.open_link(&link, "");
            assert!(web.core.board_visible());
            web.verify_auth(WebSession {
                client_id: "web-test".into(),
                nonce: ref_core::access::identity_nonce(&web.node_id),
                token: TOKEN.into(),
                expires_ms: u64::MAX,
            });
            assert_eq!(ref_core::identity::author_id(&web.core), "google:web-test-sub");
            if role == Role::Editor {
                web.dispatch_event(Event::Run(Action::OpenSettings));
                web.ui("settings", "settings:nav", UiValue::Text("account".into()));
                assert!(web.panel_json("settings").expect("settings").contains("\"settings:sign-out\""));
                web.ui("settings", "settings:sign-out", UiValue::Click);
            } else {
                assert!(web.panel_json("topBar").expect("topBar").contains("\"topbar:sign-out\""));
                web.ui("topBar", "topbar:sign-out", UiValue::Click);
            }
            assert!(web.session_store().read(WEB_SESSION).is_none());
            assert!(!ref_core::identity::author_id(&web.core).starts_with("google:"));
        }
    }

    #[test]
    fn web_sign_in_retries_immediately_after_certs_fetch_failure() {
        const TOKEN: &str = "eyJhbGciOiJSUzI1NiIsImtpZCI6InRlc3QifQ.eyJpc3MiOiJodHRwczovL2FjY291bnRzLmdvb2dsZS5jb20iLCJhdWQiOiJ3ZWItdGVzdCIsImlhdCI6OTAwLCJleHAiOjQ1OTksIm5vbmNlIjoiZjIwUkJJdFFjbzdaVnZ0T0EzWUdLMGlnaXVrTkxyd1BxZkFyZlc1RkdDUSIsImVtYWlsIjoicmV2aWV3ZXJAZXhhbXBsZS5jb20iLCJlbWFpbF92ZXJpZmllZCI6dHJ1ZSwibmFtZSI6IlJldmlld2VyIiwic3ViIjoid2ViLXRlc3Qtc3ViIiwiaGQiOiJleGFtcGxlLmNvbSJ9.rttlsn8pBriXwqZwffoRJggQv8AHe1OacXF6mKZqLdvkFN-W19pVdSGfP7zWV8Itd9udBFxkw74pJrJ57ss-inWdDceRgosm9nWQBNsZ2ew_Xvru18ftTWKVpwfViuv5xeh3dCz-XtV5M-LmTyxgM84TBoRT3HkCujnikqNdY8_hcaQ-uMBcvvd8BoClpUz7DGzOhLwLbY0PrBDb0op7Sbu-DDFGXjHhKspB_S_XV6TK3xXBLWg3Vd6r0y_nvhPTRr2TgvcGd6qa2PMeWw-7EV_aLneVTLBvLqZXxmLm7PcFRbDWdcnboN6Lv2F5rYmclo_XBU7OFHA6htgsyf2DcQ";
        const CERTS: &[u8] = br#"{"keys":[{"kid":"test","n":"rz2zTO-A-fQse6LohgD4tO-YKtvJs_eqfoThpAR20-d5ASUFU7Aily1ajdjWbEE0RHMkKqOFmbqlcOvaRZ6UC0cNZ5yup-xSlhKmAHZTRlXpL8faDP_VN5FftkTP7mAt3Iz-_aF7nDn_WYEXjhssvNMOS8ps4cYgqXIpR52dC_PL1ihPzbmzLmxQkasmmy5gM7s3Fayjmi_2dv9Cnkg3tweAfycvxhTlGTQdSPRRp97PbzSjqmhgbfuolKGLY5_FQZQnj9kJ8G0rC_gN_rmk8J1JaQMhn7ifG5yqjRQ-hhuUfsAFmb8giVsw_WRxuIEt6uZ3pmJH6K2qoZApC03nDw","e":"AQAB"}]}"#;
        let fetch_purpose = |app: &mut AppCore| app.take_effects().into_iter().find_map(|effect| match effect {
            ShellEffect::Fetch { purpose, .. } if purpose.starts_with(GOOGLE_CERTS) => Some(purpose),
            _ => None,
        });

        let (mut app, _) = auth_invite_app();
        app.ui("share", "share:sign-in", UiValue::Click);
        assert!(app.auth_callback(&format!("#state=test-state&id_token={TOKEN}")));
        let first = fetch_purpose(&mut app).expect("first signing-key fetch");
        app.file_failed(&first, "network");
        assert!(!ref_core::identity::author_id(&app.core).starts_with("google:"));

        // Immediate retry (same TestHost clock, well inside the 5-minute throttle) fetches again and succeeds.
        app.ui("share", "share:sign-in", UiValue::Click);
        assert!(app.auth_callback(&format!("#state=test-state&id_token={TOKEN}")));
        let second = fetch_purpose(&mut app).expect("immediate retry must re-fetch signing keys");
        assert_ne!(first, second);
        app.file(&second, "", CERTS.to_vec());
        assert_eq!(ref_core::identity::author_id(&app.core), "google:web-test-sub");
    }

    #[test]
    fn web_comment_writing_disables_when_capable_keeper_is_replaced_by_legacy_keeper() {
        let hello = |capable: bool| {
            let caps = if capable { vec![ref_keep::cap_keep_comments()] } else { Vec::new() };
            ref_keep::wire::encode(&ref_keep::wire::FromKeeper::Hello { v: 1, caps, limits: Default::default() }).unwrap()
        };
        let (mut app, _) = app_with_role("web_comment_downgrade", vec![], Role::Commenter, false);
        assert!(!app.core.capabilities().comments);

        app.on_sync_event(ref_sync::SyncEvent::KeeperFrame { board: "web_comment_downgrade".into(), bytes: hello(true) });
        assert!(app.core.capabilities().comments);

        // Replacing the keeper with one whose Hello omits CAP_KEEP_COMMENTS disables comment writing.
        app.on_sync_event(ref_sync::SyncEvent::KeeperFrame { board: "web_comment_downgrade".into(), bytes: hello(false) });
        assert!(!app.core.capabilities().comments);

        // A connected legacy peer does not re-enable it, while an upgraded peer does.
        let legacy_peer = ref_sync::node_id_from_key(&[32; 32]);
        let capable_peer = ref_sync::node_id_from_key(&[33; 32]);
        app.on_sync_event(ref_sync::SyncEvent::PeerCaps {
            board: "web_comment_downgrade".into(), node: legacy_peer, share2: false,
        });
        assert!(!app.core.capabilities().comments);
        app.on_sync_event(ref_sync::SyncEvent::PeerCaps {
            board: "web_comment_downgrade".into(), node: capable_peer.clone(), share2: true,
        });
        assert!(app.core.capabilities().comments);

        // Dropping the capable peer while only legacy keeper/peer remain disables writing again.
        app.on_sync_event(ref_sync::SyncEvent::PeerDown {
            board: "web_comment_downgrade".into(), node: capable_peer,
        });
        assert!(!app.core.capabilities().comments);
    }

    #[test]
    fn web_comment_writing_requires_an_upgraded_peer_or_keeper() {
        for (role, keeper) in [(Role::Editor, false), (Role::Commenter, false), (Role::Commenter, true)] {
            let (mut app, _) = app_with_role("web_comment_caps", vec![], role, false);
            assert!(!app.core.capabilities().comments);
            if keeper {
                let bytes = ref_keep::wire::encode(&ref_keep::wire::FromKeeper::Hello {
                    v: 1, caps: vec![ref_keep::cap_keep_comments()], limits: Default::default(),
                }).unwrap();
                app.on_sync_event(ref_sync::SyncEvent::KeeperFrame { board: "web_comment_caps".into(), bytes });
            } else {
                enable_peer_comments(&mut app, "web_comment_caps");
            }
            assert!(app.core.capabilities().comments, "{role:?}");
            assert_eq!(app.core.capabilities().edit, role.edits_board());
            assert_eq!(app.sync.can_write(), role.edits_board());
        }
    }

    fn enable_peer_comments(app: &mut AppCore, board: &str) {
        app.on_sync_event(ref_sync::SyncEvent::PeerCaps {
            board: board.into(), node: ref_sync::node_id_from_key(&[31; 32]), share2: true,
        });
    }

    #[test]
    fn web_commenter_selects_and_sends_presence_without_mutating_the_board() {
        let item = make_note_node("note", 0., 0., "Review");
        let (mut app, _) = app_with_role("web_comment_selection", vec![item], Role::Commenter, false);
        enable_peer_comments(&mut app, "web_comment_selection");
        internet(&mut app);
        let node = app.node_id.clone();
        app.dispatch_event(Event::Net(net::In::Started { board: "web_comment_selection".into(), ticket: node.clone(), node }));
        let [x, y] = screen_center(&app, "note");
        let before = item_pos(&app, "note");
        app.pointer("down", 1, x, y, 0, 0, "mouse", 1);
        app.pointer("up", 1, x, y, 0, 0, "mouse", 1);
        let selection = app.core.panel(Panel::Selection).expect("Commenter selection bar");
        assert_eq!(selection.children.iter().map(|node| node.id.as_str()).collect::<Vec<_>>(), ["sel:comments"]);
        assert!(!app.panels().iter().any(|name| matches!(*name, "dock" | "properties" | "layers" | "contextMenu")));
        app.pointer("move", 1, x + 5.0, y, 0, 0, "mouse", 0);
        assert!(app.sync.queued_out().iter().any(|out| matches!(out, net::Out::Presence { presence, .. }
            if presence.cursor.is_some() && presence.selection == ["note"] && presence.live.is_empty())));
        app.pointer("down", 1, x, y, 0, 0, "mouse", 1);
        app.pointer("move", 1, x + 80.0, y, 0, 0, "mouse", 0);
        app.pointer("up", 1, x + 80.0, y, 0, 0, "mouse", 1);
        app.key("Delete", "Delete", 0, true);
        assert_eq!(item_pos(&app, "note"), before);
    }

    #[test]
    fn web_commenter_pending_includes_offline_comments() {
        let (mut app, _) = app_with_role("web_comment_pending", vec![], Role::Commenter, false);
        enable_peer_comments(&mut app, "web_comment_pending");
        app.on_sync_event(ref_sync::SyncEvent::PeerDown {
            board: "web_comment_pending".into(), node: ref_sync::node_id_from_key(&[31; 32]),
        });
        assert!(!app.pending().unsent);
        app.dispatch_event(Event::Run(Action::BoardComments));
        app.ui("comments", "comments:draft:@board", UiValue::Text("Needs review".into()));
        app.ui("comments", "comments:post:@board", UiValue::Click);
        assert!(app.pending().unsent);
    }

    #[test]
    fn web_viewer_can_read_comments_and_cannot_post() {
        let mut item = make_note_node("note", 0., 0., "Review");
        item.comment = "Check the lighting".into();
        let (mut app, _) = app_with_role("web_viewer_comment", vec![item], Role::Viewer, true);
        assert!(app.core.capabilities().comments);
        let [x, y] = screen_center(&app, "note");
        app.pointer("down", 1, x, y, 0, 0, "touch", 1);
        app.pointer("up", 1, x, y, 0, 0, "touch", 1);
        app.ui("selection", "sel:comments", UiValue::Click);
        assert!(app.panels().contains(&"itemComments"));
        app.ui("itemComments", "comments:draft:note", UiValue::Text("Unwanted change".into()));
        app.ui("itemComments", "comments:post:note", UiValue::Click);
        let thread = ref_core::panels::comments::effective_thread(&app.core, "note").unwrap();
        assert_eq!(thread.entries.len(), 1);
        assert_eq!(thread.entries[0].text, "Check the lighting");
    }

    /// An owner device that kept `board` online with an edit and a view link: the two link URLs, the keep id,
    /// and the keeper's `Opened` and snapshot `Entry` frames as a guest would receive them.
    fn kept_board(board: &str) -> (String, String, [u8; 16], Vec<u8>, Vec<u8>) {
        use ref_keep::wire::{FromKeeper, ToKeeper};
        let owner_key = [41u8; 32];
        let (files, _) = seed_with_role(board, &owner_key, &[42u8; 32], vec![make_note_node("n", 0.0, 0.0, "hi")], Role::Viewer);
        let mut o = bare_app(owner_key, files);
        internet(&mut o);
        ref_core::keep::set_keeper(&mut o.core, Some(format!("{}@https://relay.test", ref_sync::node_id_from_key(&[99; 32]))));
        // Record 1 waits for the keeper's Hello (R6); on a live keeper the Hello comes before turn-on.
        let hello = ref_keep::wire::encode(&FromKeeper::Hello { v: 1, caps: vec![], limits: Default::default() }).unwrap();
        o.on_sync_event(ref_sync::SyncEvent::KeeperFrame { board: board.into(), bytes: hello });
        let mut link = |role| {
            let fx = ref_core::access::create_link(&mut o.core, board, role, false).unwrap();
            fx.into_iter().find_map(|e| match e { Effect::Copy(url) => Some(url), _ => None }).expect("link URL")
        };
        let (edit, view) = (link(Role::Editor), link(Role::Viewer));
        let fx = ref_core::keep::turn_on(&mut o.core, board).unwrap();
        let (keep, record, snapshot) = fx
            .iter()
            .find_map(|e| match e {
                Effect::Net(net::Out::KeepSend { frame, .. }) => match ref_keep::wire::decode(frame).ok()? {
                    ToKeeper::Put { keep, record, snapshot, .. } => Some((keep, record, snapshot?)),
                    _ => None,
                },
                _ => None,
            })
            .expect("turn_on sends Put with the snapshot");
        let state = ref_keep::wire::State { rev: 1, epoch: 1, snap_seq: 1, head_seq: 1, log_bytes: 0, blob_bytes: 0 };
        let opened = ref_keep::wire::encode(&FromKeeper::Opened { keep, record, state }).unwrap();
        let entry = ref_keep::wire::encode(&FromKeeper::Entry { keep, seq: 1, entry: snapshot }).unwrap();
        (edit, view, keep, opened, entry)
    }

    #[test]
    fn pointer_pressure_only_reaches_ink_from_the_pen_and_survives_lift() {
        use ref_core::tool::DrawMode;

        for device in ["mouse", "touch", "pen"] {
            let (mut app, _host) = app_with_role("pen_pressure", Vec::new(), Role::Owner, false);
            let state = app.core.ui_state(false, false);
            app.core.dispatch(Event::Run(Action::DrawMode(DrawMode::Pen)), &state);

            app.pointer_pressure("down", 1, 400.0, 300.0, 0, 0, device, 1, 0.2);
            let first = if device == "pen" { 51 } else { 128 };
            assert_eq!(app.core.live_ink().unwrap().pressures, &[first; 2], "{device}");
            let frames = app.take_frames();
            assert!(frames.iter().any(|bytes| {
                use ref_canvas::protocol::{Op, decode};
                decode(bytes).is_ok_and(|frame| frame.ops.iter().any(|op| {
                    matches!(op, Op::Node(n) if n.id >= 0x4000_0000 && n.parent == ref_scene::board::WORLD)
                }))
            }), "the wasm host sends the high-ID overlay: {device}");

            app.pointer_pressure("move", 1, 440.0, 320.0, 0, 0, device, 0, 0.35);
            app.pointer_pressure("move", 1, 480.0, 340.0, 0, 0, device, 0, 0.9);
            let expected = app.core.live_ink().unwrap().pressures.to_vec();
            if device == "pen" {
                assert_eq!(expected, [51, 89, 230]);
            } else {
                assert!(expected.last().unwrap() < &128);
            }

            app.pointer_pressure("up", 1, 480.0, 340.0, 0, 0, device, 1, 0.0);
            let board = app.core.board().expect("board open");
            let stroke = board.items().into_iter()
                .find(|n| n.kind == ref_editor::Kind::Path)
                .expect("pen stroke created");
            assert_eq!(stroke.pressures.as_deref(), Some(expected.as_slice()), "{device}");
        }

        // A stylus that reports 0 on contact still draws with its later readings.
        let (mut app, _host) = app_with_role("pen_zero_down", Vec::new(), Role::Owner, false);
        let state = app.core.ui_state(false, false);
        app.core.dispatch(Event::Run(Action::DrawMode(DrawMode::Pen)), &state);
        app.pointer_pressure("down", 1, 400.0, 300.0, 0, 0, "pen", 1, 0.0);
        app.pointer_pressure("move", 1, 440.0, 320.0, 0, 0, "pen", 0, 0.8);
        assert_eq!(app.core.live_ink().unwrap().pressures.last(), Some(&204));
    }

    #[test]
    fn keeper_events_reach_the_core_and_a_kept_snapshot_gives_a_link_guest_its_role() {
        let board = "kept_board";
        let (edit, view, keep, opened, entry) = kept_board(board);
        for (url, editor) in [(edit, true), (view, false)] {
            let mut g = bare_app([43u8; 32], BTreeMap::new());
            g.set_viewport(1280.0, 800.0, 2.0);
            g.open_link(&url, "Guest A");
            internet(&mut g);
            // K5 opens the keeper from `open_link`; the bridge is tested here, so it is opened by hand.
            assert!(!ref_core::keep::open(&mut g.core, board, Some(keep), None).is_empty());
            let frame = |bytes: &Vec<u8>| ref_sync::SyncEvent::KeeperFrame { board: board.into(), bytes: bytes.clone() };
            g.on_sync_event(frame(&opened));
            assert!(ref_core::keep::is_kept(&g.core, board), "the Opened frame reached the core");
            assert_eq!(g.core.capabilities(), Capabilities::viewer(), "no role before the kept snapshot");
            assert!(!g.sync.can_write());
            g.on_sync_event(frame(&entry));
            let role = if editor { Role::Editor } else { Role::Viewer };
            assert_eq!(ref_core::keep::link_role(&g.core, board), Some(role));
            let caps = if editor { Capabilities::web_editor() } else { Capabilities::viewer() };
            assert_eq!(g.core.capabilities(), caps, "capabilities for {role:?}");
            assert_eq!(g.sync.can_write(), editor);
        }
    }

    #[test]
    fn finishing_a_kept_note_sends_the_final_text_before_unload() {
        use ref_keep::wire::{self, FromKeeper, ToKeeper};

        let board = "kept_close";
        let (edit, _, keep, opened, snapshot) = kept_board(board);
        let open_guest = |seed| {
            let mut app = bare_app([seed; 32], BTreeMap::new());
            app.set_viewport(1280.0, 800.0, 1.0);
            app.open_link(&edit, "Guest");
            internet(&mut app);
            assert!(!ref_core::keep::open(&mut app.core, board, Some(keep), None).is_empty());
            for bytes in [&opened, &snapshot] {
                app.on_sync_event(ref_sync::SyncEvent::KeeperFrame { board: board.into(), bytes: bytes.clone() });
            }
            app
        };
        let mut first = open_guest(43);
        first.ui("dock", "dock:note", UiValue::Click);
        first.pointer("down", 1, 640.0, 480.0, 0, 0, "mouse", 1);
        first.pointer("up", 1, 640.0, 480.0, 0, 0, "mouse", 1);
        let note = first.editing().expect("new note opens an edit").to_owned();
        first.text_input("typed");
        first.send_now(1000.0);

        first.text_input("typed then closed");
        first.text_key("Escape", "Escape", 0);
        assert!(first.pending().unsent);

        let updates: Vec<_> = first.sync.queued_out().iter().filter_map(|out| match out {
            net::Out::KeepSend { frame, .. } => match wire::decode(frame).unwrap() {
                ToKeeper::Append { entry, .. } => Some(entry),
                _ => None,
            },
            _ => None,
        }).collect();
        assert_eq!(updates.len(), 2, "ending the edit sends the latest text before unload, even with an append in flight");
        let mut next = open_guest(44);
        for (seq, entry) in (2..).zip(updates) {
            let bytes = wire::encode(&FromKeeper::Entry { keep, seq, entry }).unwrap();
            next.on_sync_event(ref_sync::SyncEvent::KeeperFrame { board: board.into(), bytes });
        }
        assert_eq!(next.item_text(&note).as_deref(), Some("typed then closed"));
    }

    #[test]
    fn sharp_text_follows_settings_panel_and_persisted_settings() {
        let (mut editor, _host) = app_with_role("sharp_text_setting", vec![], Role::Editor, false);
        assert!(editor.sharp_text(), "sharpText is on by default");
        editor.ui("settings", "setting:sharpText", UiValue::Bool(false));
        assert!(!editor.sharp_text(), "sharpText turns off");
        editor.ui("settings", "setting:sharpText", UiValue::Bool(true));
        assert!(editor.sharp_text(), "sharpText turns back on");

        let mut files = BTreeMap::new();
        files.insert("settings.json".into(), br#"{"sharpText":true}"#.to_vec());
        let seeded = bare_app([44u8; 32], files);
        assert!(seeded.sharp_text(), "sharpText loads true from persisted settings.json");
    }

    #[test]
    fn open_link_carries_guest_name_to_core_identity_and_sync() {
        let owner_key = [45u8; 32];
        let viewer_key = [46u8; 32];
        let fallback = {
            let bare = bare_app(viewer_key, BTreeMap::new());
            ref_core::identity::author_name(&bare.core)
        };
        assert!(fallback.starts_with("Guest "), "expected node nickname, got {fallback}");

        let long_input = "A".repeat(50);
        let long_expected = "A".repeat(40);
        let cases: &[(&str, &str)] = &[
            ("  Ann  ", "Ann"),
            (&long_input, &long_expected),
            ("Guest", &fallback),
            ("", &fallback),
            ("Me", &fallback),
        ];

        for (i, (input, expected)) in cases.iter().enumerate() {
            let (files, link) = seed_admitted_fixture_files(&format!("name_board_{i}"), &owner_key, &viewer_key, vec![]);
            let mut app = bare_app(viewer_key, files);
            app.set_viewport(800.0, 600.0, 1.0);
            app.open_link(&link, input);
            assert_eq!(ref_core::identity::author_name(&app.core), *expected, "author_name for {input:?}");
            let spawns = app.drain_pending_spawns();
            assert!(!spawns.is_empty(), "expected SpawnRequest for {input:?}");
            assert_eq!(spawns[0].2.name, *expected, "SpawnRequest user.name for {input:?}");
        }
    }

    #[test]
    fn reduced_motion_settles_in_flight_focus_and_local_fixture_renders_editor() {
        let host = Rc::new(TestHost::new());
        let mut app = AppCore::new(
            host.clone(),
            ParsedStartOptions {
                node_key: [47; 32],
                files: BTreeMap::new(),
                locales: vec!["en-US".into()],
                platform: Platform::Mac,
                touch: false,
                limits: None,
            },
        );
        app.set_viewport(800.0, 600.0, 1.0);
        let hash_a = "a".repeat(64);
        let hash_b = "b".repeat(64);
        app.open_local_fixture("local-test", &[hash_a, hash_b]);
        assert!(app.core.capabilities().edit, "local fixture opens with editor capabilities");
        assert!(app.panels().contains(&"dock"), "editor panels active");
        assert!(!app.take_frames().is_empty(), "initial frame emitted");

        // Double-click the first image to start a focus animation, then enable reduced motion mid-flight.
        let img = app.core.board().unwrap().get("img-a").unwrap();
        let at = app.core.shown_camera().to_screen([img.x + img.width / 2.0, img.y + img.height / 2.0]);
        app.pointer("down", 1, at[0], at[1], 0, 0, "mouse", 2);
        app.pointer("up", 1, at[0], at[1], 0, 0, "mouse", 2);
        assert!(app.core.camera_animating(), "focus animation started");
        let _ = app.take_frames();
        let wakes_before = host.wakes.get();
        app.set_reduced_motion(true);
        assert!(!app.core.camera_animating(), "enabling reduced motion clears in-flight animation");
        assert!(host.wakes.get() > wakes_before, "wakes shell to present the settled view");
        let settled_frames = app.take_frames();
        assert!(!settled_frames.is_empty(), "settled view frame emitted immediately");
        assert_eq!(app.core.shown_camera(), app.core.camera());
    }

    #[test]
    fn held_s_probe_caches_decoded_image_updates_overlay_hud_and_copies_once_on_key_up() {
        let asset = "e".repeat(64);
        let image = make_image_node("img", 0., 0., 200., 100., &asset);
        let (mut app, _host) = app_with_role("probe_board", vec![image], Role::Editor, false);
        let cam = app.core.shown_camera();
        let left = cam.to_screen([40., 50.]);
        let right = cam.to_screen([160., 50.]);

        let mut png = image::RgbaImage::new(2, 1);
        png.put_pixel(0, 0, image::Rgba([0xaa, 0x22, 0x11, 0xff]));
        png.put_pixel(1, 0, image::Rgba([0x11, 0x55, 0xcc, 0xff]));
        let mut bytes = Vec::new();
        png.write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Png).unwrap();

        // Hold S and press on left half of image: queues 1 async pixel read outside adjust_pick.
        app.key("s", "KeyS", 0, true);
        app.pointer("down", 1, left[0], left[1], 0, 0, "mouse", 1);
        let first_read = app.pending_adjust_pick.take().expect("first PickPixel queues async blob read");
        assert!(first_read.adjust.is_none());
        app.finish_adjust_pick(first_read, &bytes);
        let _ = app.take_effects();

        // HUD shows #AA2211 (+ RGB/HSV readout) + swatch dot in overlay_json; no copy yet.
        assert_eq!(
            app.core.hud_view().map(|h| (h.text, h.swatch)),
            Some(("#AA2211  RGB 170, 34, 17  HSV 7°, 90%, 67%".into(), Some([0xaa, 0x22, 0x11]))),
        );
        let ov: serde_json::Value = serde_json::from_str(&app.overlay_json().unwrap()).unwrap();
        let hud_part = ov["parts"].as_array().unwrap().iter().find(|p| p["key"] == "pointer-hud").expect("pointer-hud label");
        assert_eq!(hud_part["style"], "hud");
        assert_eq!(hud_part["text"], "#AA2211  RGB 170, 34, 17  HSV 7°, 90%, 67%");
        assert_eq!(hud_part["dot"], "#aa2211");

        // Moving to right half hits the 1-entry cache synchronously without queueing another decode.
        app.pointer("move", 1, right[0], right[1], 0, 0, "mouse", 0);
        assert!(app.pending_adjust_pick.is_none(), "cached image must not re-decode on pointer move");
        assert_eq!(app.core.hud_view().map(|h| h.text), Some("#1155CC  RGB 17, 85, 204  HSV 218°, 92%, 80%".into()));

        // Releasing S with stationary pointer dispatches HeldKeyUp('s'), copies hex once, clears HUD.
        assert!(app.key("s", "KeyS", 0, false), "HeldKeyUp('s') reports handled so shell drains effects");
        assert!(app.core.hud_view().is_none());
        let fx = app.take_effects();
        let copies: Vec<_> = fx.iter().filter(|e| matches!(e, ShellEffect::Copy { text } if text == "#1155cc")).collect();
        assert_eq!(copies.len(), 1, "expected exactly one clipboard copy on S release: {fx:?}");

        // Later pointer up does not copy again.
        app.pointer("up", 1, right[0], right[1], 0, 0, "mouse", 1);
        let up_fx = app.take_effects();
        assert!(!up_fx.iter().any(|e| matches!(e, ShellEffect::Copy { .. })));
    }

    #[test]
    fn held_s_probe_coalesces_reads_drops_stale_ones_and_releases_the_cache() {
        let image = make_image_node("img", 0., 0., 200., 100., &"f".repeat(64));
        let (mut app, _host) = app_with_role("probe_race", vec![image], Role::Editor, false);
        let cam = app.core.shown_camera();
        let left = cam.to_screen([40., 50.]);
        let right = cam.to_screen([160., 50.]);
        let void = cam.to_screen([100., 400.]);
        let mut png = image::RgbaImage::new(2, 1);
        png.put_pixel(0, 0, image::Rgba([0xaa, 0x22, 0x11, 0xff]));
        png.put_pixel(1, 0, image::Rgba([0x11, 0x55, 0xcc, 0xff]));
        let mut bytes = Vec::new();
        png.write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Png).unwrap();

        // Two cache misses while the first read runs: the newer one replaces the queued request.
        app.key("s", "KeyS", 0, true);
        app.pointer("down", 1, left[0], left[1], 0, 0, "mouse", 1);
        let first = app.pending_adjust_pick.take().expect("first read");
        app.reading_pixel_pick = true; // what `spawn_adjust_reads` sets while `first` is in flight
        app.pointer("move", 1, right[0], right[1], 0, 0, "mouse", 0);
        assert!(app.pending_adjust_pick.is_some(), "a miss during a read only queues the latest request");
        // The stale first read fills the cache but answers the newer request, not its own point.
        app.finish_adjust_pick(first, &bytes);
        assert!(!app.reading_pixel_pick);
        assert!(app.pending_adjust_pick.is_none(), "queued request answered from the fresh cache");
        assert_eq!(app.core.hud_view().map(|h| h.text), Some("#1155CC  RGB 17, 85, 204  HSV 218°, 92%, 80%".into()));

        // A late read for an older sample never overwrites a newer synchronous void sample.
        app.pixel_image_cache = None;
        app.pointer("move", 1, left[0], left[1], 0, 0, "mouse", 0);
        let late = app.pending_adjust_pick.take().expect("cache miss read");
        app.pointer("move", 1, void[0], void[1], 0, 0, "mouse", 0);
        let void_hud = app.core.hud_view().map(|h| h.text);
        assert_ne!(void_hud, Some("#AA2211".into()));
        app.finish_adjust_pick(late, &bytes);
        assert_eq!(app.core.hud_view().map(|h| h.text), void_hud, "stale read dropped");
        assert!(app.pixel_image_cache.is_some());

        // Releasing the image cache (and a board change) drops the decoded copy.
        app.dispatch_event(Event::Run(Action::ReleaseImageCache));
        assert!(app.pixel_image_cache.is_none());
    }

    #[test]
    fn keys_swallowed_by_an_active_drag_report_handled() {
        let image = make_image_node("img", 0., 0., 200., 100., &"a".repeat(64));
        let (mut app, _host) = app_with_role("swallow", vec![image], Role::Editor, false);
        let [x, y] = screen_center(&app, "img");
        app.pointer("down", 1, x, y, 0, 0, "mouse", 1);
        app.pointer("move", 1, x + 40., y + 20., 0, 0, "mouse", 0);
        assert!(app.core.gesture_active());
        // Ctrl+S / F3 / Space must be blocked in the browser (preventDefault) while the drag owns keys.
        assert!(app.key("s", "KeyS", 4, true));
        assert!(app.key("F3", "F3", 0, true));
        assert!(app.key(" ", "Space", 0, true));
        assert!(app.core.gesture_active(), "swallowed keys keep the drag");
    }

    #[test]
    fn v2_web_shell_eraser_wheel_frame_perf_and_notices() {
        use ref_core::tool::{DrawMode, Tool};

        let asset = "a".repeat(64);
        let mut gif = make_image_node("g1", 0., 0., 100., 100., &asset);
        gif.kind = ref_editor::Kind::Gif;
        let mut note = ref_core::tool::place(ref_core::tool::Tool::Note, [200., 0.], 1., 0).unwrap();
        note.id = "n1".into();
        note.text = "file:///tmp/notes.txt".into();
        note.width = 240.;
        note.height = 40.;
        let (mut app, _host) = app_with_role("v2_shell", vec![gif, note], Role::Owner, false);
        let state = app.core.ui_state(false, false);

        // 1. Stylus eraser end (`button = 5`) swaps DrawMode to Eraser on down and restores on up/cancel (#163).
        app.core.dispatch(Event::Run(Action::Tool(Tool::Draw)), &state);
        app.core.dispatch(Event::Run(Action::DrawMode(DrawMode::Pen)), &state);
        app.pointer_pressure("down", 1, 200., 200., 5, 0, "pen", 1, 0.5);
        assert_eq!(app.core.draw_mode(), DrawMode::Eraser);
        app.pointer_pressure("up", 1, 220., 200., 5, 0, "pen", 1, 0.0);
        assert_eq!(app.core.draw_mode(), DrawMode::Pen);

        app.pointer_pressure("down", 2, 200., 200., 5, 0, "pen", 1, 0.5);
        assert_eq!(app.core.draw_mode(), DrawMode::Eraser);
        app.pointer_pressure("cancel", 2, 200., 200., 5, 0, "pen", 0, 0.0);
        assert_eq!(app.core.draw_mode(), DrawMode::Pen);
        app.core.dispatch(Event::Run(Action::Tool(Tool::Select)), &state);

        // 2. Precise trackpad wheel pans when trackpadGestures is auto, zooms when forced to mouse (#137).
        let cam_before = app.core.camera();
        app.wheel_detected(400., 300., 0., 40., 0, true);
        let cam_pan = app.core.camera();
        assert_eq!(cam_pan.zoom, cam_before.zoom);
        assert_ne!((cam_pan.x, cam_pan.y), (cam_before.x, cam_before.y));
        app.dispatch_event(Event::Set(
            "trackpadGestures".into(),
            ref_core::settings::Value::Text("mouse".into()),
        ));
        app.wheel_detected(400., 300., 0., -40., 0, true);
        assert_ne!(app.core.camera().zoom, cam_pan.zoom);

        // 3. ConfigurePerf emits cpuPct (#154).
        let prev_caps = app.core.capabilities();
        app.core.set_capabilities(Capabilities { library: true, ..prev_caps });
        app.dispatch_event(Event::Run(Action::OpenSettings));
        app.ui("settings", "setting:cpuAllocationPct", UiValue::Text("50".into()));
        let fx = app.take_effects();
        assert!(fx.iter().any(|e| matches!(e, ShellEffect::ConfigurePerf { cpu_pct: 50 })));
        app.dispatch_event(Event::Run(Action::ClosePopover));
        app.core.set_capabilities(prev_caps);

        // 4. ExtractMediaFrame -> ShellEffect::ExtractFrame, and frame_png places a static image (#34).
        let g_at = screen_center(&app, "g1");
        app.pointer("down", 10, g_at[0], g_at[1], 0, 0, "mouse", 1);
        app.pointer("up", 10, g_at[0], g_at[1], 0, 0, "mouse", 1);
        app.dispatch_event(Event::Run(Action::CopyFrame));
        let fx = app.take_effects();
        assert!(fx.iter().any(|e| matches!(
            e,
            ShellEffect::ExtractFrame { id, asset: Some(a), drag_out: false } if id == "g1" && a == &asset
        )));
        let mut png = image::RgbaImage::new(2, 2);
        png.put_pixel(0, 0, image::Rgba([10, 20, 30, 255]));
        let mut png_bytes = Vec::new();
        png.write_to(&mut std::io::Cursor::new(&mut png_bytes), image::ImageFormat::Png).unwrap();
        app.frame_png("g1", png_bytes.clone(), false);
        let fx = app.take_effects();
        assert!(fx.iter().any(|e| matches!(e, ShellEffect::CopyImage { png } if png == &png_bytes)));

        // 5. OpenLocalPath surfaces a browser notice instead of being dropped (#70).
        let dropped_before = app.dropped_effects;
        let n_at = screen_center(&app, "n1");
        app.pointer("down", 11, n_at[0], n_at[1], 0, 0, "mouse", 2);
        app.pointer("up", 11, n_at[0], n_at[1], 0, 0, "mouse", 2);
        app.pointer("down", 12, n_at[0], n_at[1], 0, ref_core::nav::CMD as u32, "mouse", 1);
        app.pointer("up", 12, n_at[0], n_at[1], 0, ref_core::nav::CMD as u32, "mouse", 1);
        assert_eq!(app.dropped_effects, dropped_before);
        let toasts = app.panel_json("toasts").unwrap_or_default();
        assert!(toasts.contains("desktop app"), "{toasts}");
        assert!(ref_core::i18n::register_pack("xx-invalid", "{}").is_none());
        app.text_blur();

        // 6. HTTPS media-url fetch network failure reports a CORS hint (#35).
        app.dispatch_event(Event::Run(Action::AddMediaUrl));
        app.ui("importMedia", "import-media:url-input", UiValue::Text("https://blocked.example.com/page.html".into()));
        app.ui("importMedia", "import-media:submit", UiValue::Click);
        let fx = app.take_effects();
        let fetch_purpose = fx.iter().find_map(|e| match e {
            ShellEffect::Fetch { purpose, .. } => Some(purpose.clone()),
            _ => None,
        }).unwrap_or_else(|| panic!("fetch effect emitted, fx={fx:?}, panel={:?}", app.panel_json("importMedia")));
        app.file_failed(&fetch_purpose, "network");
        let panel = app.panel_json("importMedia").unwrap_or_default();
        assert!(panel.contains("CORS"), "{panel}");

        // 7. Pin UI toggle in topBar updates chrome_pinned() and hoverless touch stays pinned.
        assert!(app.chrome_pinned());
        app.ui("topBar", "topbar:pin", UiValue::Click);
        assert!(!app.chrome_pinned());
        app.set_hover_capable(false);
        assert!(app.chrome_pinned());
        assert!(!app.panel_json("topBar").unwrap_or_default().contains("topbar:pin"));
        app.set_hover_capable(true);
        assert!(!app.chrome_pinned());
        app.ui("topBar", "topbar:pin", UiValue::Click);
        assert!(app.chrome_pinned());
    }

    #[test]
    fn settings_hides_auto_optimize_and_rules_on_web() {
        let (mut app, _host) = app_with_role("opt_hidden", Vec::new(), Role::Owner, false);
        app.dispatch_event(Event::Set(
            "autoOptimizeImages".into(),
            ref_core::settings::Value::Bool(true),
        ));
        app.dispatch_event(Event::Run(Action::OpenSettings));
        app.ui("settings", "settings:nav", UiValue::Text("images".into()));
        let json = app.panel_json("settings").expect("settings panel");
        for hidden in [
            "group:OptimizeRules",
            "settings:optrule:add",
            "setting:autoOptimizeImages",
            "setting:autoOptimizeMaxSize",
            "setting:autoOptimizeFormat",
            "setting:autoOptimizeJpgQuality",
            "setting:autoOptimizeRules",
        ] {
            assert!(!json.contains(hidden), "unexpected {hidden} in web settings");
        }
        app.ui("settings", "settings:optrule:add", UiValue::Click);
        assert!(ref_core::optimize_rules::load(&app.core).is_empty());
    }
}
