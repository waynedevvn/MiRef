//! Tab favicon: a small thumbnail of the board's lead image, like a site's favicon in Chrome.
//!
//! Each [`Studio`](crate::Studio) owns a [`FaviconState`]. After every event it asks the state
//! whether the board's lead image changed (a cheap revision check, never a disk read per frame);
//! only then is the blob read once and decoded + downscaled to [`FAVICON_PX`] square off the UI
//! thread, so a tab never holds a full-size image. The window host reads the stored value when it
//! builds the [`TabView`](super::tab_strip::TabView)s, which keeps GPUI re-entrancy simple.

use gpui_kit::Image;
use ref_editor::Node;
use std::sync::Arc;

/// Edge of the stored favicon in pixels (15 logical px at 3x).
pub(crate) const FAVICON_PX: u32 = 48;

/// Identity of a favicon: which board, cut from which blob.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FaviconKey {
    pub board_id: String,
    pub hash: String,
}

/// A decoded favicon. Equality is the key, never the pixels.
#[derive(Clone)]
pub(crate) struct Favicon {
    pub key: FaviconKey,
    pub image: Arc<Image>,
}

impl PartialEq for Favicon {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
    }
}
impl Eq for Favicon {}

impl std::fmt::Debug for Favicon {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Favicon").field("key", &self.key).finish_non_exhaustive()
    }
}

/// What the owner has to do after [`FaviconState::refresh`].
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// Nothing changed.
    Idle,
    /// The board no longer has a favicon image; drop this one (if any) from the GPU.
    Clear(Option<Favicon>),
    /// Read this blob, downscale it and call [`FaviconState::finish`].
    Load(FaviconKey),
}

/// Per-studio favicon cache: one entry for the open board.
#[derive(Default)]
pub(crate) struct FaviconState {
    /// `(board id, revision)` last inspected.
    seen: Option<(Option<String>, (u64, u64))>,
    /// The key the favicon should have (a load for it is in flight or done).
    want: Option<FaviconKey>,
    ready: Option<Favicon>,
}

impl FaviconState {
    /// The decoded favicon to paint, if it is loaded.
    pub(crate) fn ready(&self) -> Option<&Favicon> {
        self.ready.as_ref()
    }

    /// Forget everything and hand back the image to free (tab closed).
    pub(crate) fn take(&mut self) -> Option<Favicon> {
        self.seen = None;
        self.want = None;
        self.ready.take()
    }

    /// Re-check the board; `items` is only scanned when the revision changed.
    pub(crate) fn refresh(
        &mut self,
        board_id: Option<&str>,
        revision: (u64, u64),
        items: impl FnOnce() -> Vec<Node>,
    ) -> Step {
        let seen = (board_id.map(str::to_owned), revision);
        if self.seen.as_ref() == Some(&seen) {
            return Step::Idle;
        }
        self.seen = Some(seen);
        let items = items();
        let refs: Vec<&Node> = items.iter().collect();
        let key = board_id.and_then(|board_id| {
            ref_core::library::favicon_hash(&refs)
                .map(|hash| FaviconKey { board_id: board_id.to_owned(), hash })
        });
        if key == self.want {
            return Step::Idle;
        }
        self.want = key.clone();
        match key {
            None => Step::Clear(self.ready.take()),
            Some(key) => {
                if self.ready.as_ref().is_some_and(|f| f.key == key) {
                    Step::Idle
                } else {
                    Step::Load(key)
                }
            }
        }
    }

    /// Store a finished load. Returns the image it replaced (to free) or, when the result is stale,
    /// the new image itself (also to free).
    pub(crate) fn finish(&mut self, key: FaviconKey, image: Option<Arc<Image>>) -> Option<Favicon> {
        let image = image?;
        let favicon = Favicon { key, image };
        if self.want.as_ref() == Some(&favicon.key) {
            self.ready.replace(favicon)
        } else {
            Some(favicon)
        }
    }
}

/// Decode `bytes`, centre-crop to a square and downscale to [`FAVICON_PX`], re-encoded as PNG.
pub(crate) fn downscale(bytes: &[u8]) -> Option<Vec<u8>> {
    let decoded = image::load_from_memory(bytes).ok()?;
    let side = decoded.width().min(decoded.height());
    if side == 0 {
        return None;
    }
    let (x, y) = ((decoded.width() - side) / 2, (decoded.height() - side) / 2);
    let small = decoded
        .crop_imm(x, y, side, side)
        .resize_exact(FAVICON_PX, FAVICON_PX, image::imageops::FilterType::Triangle)
        .to_rgba8();
    let mut out = std::io::Cursor::new(Vec::new());
    small.write_to(&mut out, image::ImageFormat::Png).ok()?;
    Some(out.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(kind: &str, w: f64, asset: Option<&str>) -> Node {
        serde_json::from_value(serde_json::json!({
            "id": "n", "kind": kind, "x": 0, "y": 0, "width": w, "height": 100, "rotation": 0,
            "opacity": 1, "z": 0, "locked": false, "name": "", "fill": "#000000",
            "stroke": "transparent", "strokeWidth": 0, "text": "", "fontSize": 24, "points": [],
            "asset": asset, "url": null, "comment": "" }))
        .unwrap()
    }

    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(w, h, image::Rgba([200, 40, 40, 255]))
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    fn fake() -> Arc<Image> {
        Arc::new(Image::from_bytes(gpui_kit::ImageFormat::Png, png(2, 2)))
    }

    #[test]
    fn refresh_loads_once_per_lead_image_and_clears_without_one() {
        let hash = "c".repeat(64);
        let img = vec![node("image", 100., Some(&hash))];
        let mut state = FaviconState::default();
        let key = FaviconKey { board_id: "b1".into(), hash: hash.clone() };

        assert_eq!(state.refresh(Some("b1"), (1, 1), || img.clone()), Step::Load(key.clone()));
        // Same revision: not even scanned.
        assert_eq!(state.refresh(Some("b1"), (1, 1), || unreachable!()), Step::Idle);
        // New revision, same lead image: nothing to do.
        assert_eq!(state.refresh(Some("b1"), (1, 2), || img.clone()), Step::Idle);
        assert!(state.finish(key.clone(), Some(fake())).is_none());
        assert_eq!(state.ready().map(|f| &f.key), Some(&key));
        // Still the same image after the load finished.
        assert_eq!(state.refresh(Some("b1"), (1, 3), || img.clone()), Step::Idle);
        // The image is deleted: fallback icon, GPU image handed back.
        let step = state.refresh(Some("b1"), (1, 4), || vec![node("note", 100., None)]);
        assert!(matches!(step, Step::Clear(Some(f)) if f.key == key));
        assert!(state.ready().is_none());
    }

    #[test]
    fn board_without_image_or_id_has_no_favicon_and_stale_loads_are_dropped() {
        let mut state = FaviconState::default();
        assert_eq!(state.refresh(Some("b1"), (1, 1), Vec::new), Step::Idle);
        assert_eq!(state.refresh(None, (1, 2), || vec![node("image", 9., Some(&"d".repeat(64)))]), Step::Idle);
        assert!(state.ready().is_none());

        let (a, b) = ("a".repeat(64), "b".repeat(64));
        let first = state.refresh(Some("b1"), (1, 3), || vec![node("image", 9., Some(&a))]);
        assert!(matches!(first, Step::Load(_)));
        let Step::Load(second) = state.refresh(Some("b1"), (1, 4), || vec![node("image", 9., Some(&b))]) else {
            panic!("second image must load");
        };
        // The first load finishes late: it is stale and returned to be freed.
        let stale = FaviconKey { board_id: "b1".into(), hash: a };
        assert!(state.finish(stale, Some(fake())).is_some());
        assert!(state.ready().is_none());
        assert!(state.finish(second.clone(), Some(fake())).is_none());
        assert_eq!(state.ready().map(|f| &f.key), Some(&second));
        assert_eq!(state.take().map(|f| f.key), Some(second));
        assert!(state.ready().is_none());
    }

    #[test]
    fn downscale_crops_to_a_small_square_and_rejects_garbage() {
        for (w, h) in [(400, 100), (60, 300), (10, 10)] {
            let small = image::load_from_memory(&downscale(&png(w, h)).unwrap()).unwrap();
            assert_eq!((small.width(), small.height()), (FAVICON_PX, FAVICON_PX));
        }
        assert!(downscale(b"not an image").is_none());
    }
}
