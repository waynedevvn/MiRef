//! Shelf packing and non-live LRU eviction for field and colour glyphs.
//! Cell pixels leave through `take_uploads`; there is no CPU copy of a page.
use crate::emoji::{BitmapCell, BitmapKey, MAX_CELL_SIDE};
use crate::field::{Cell, GlyphKey, Made, PAGE};
use crate::fonts::font_epoch;
use etagere::{AllocId, AtlasAllocator, size2};
use std::collections::{HashMap, HashSet};
use std::hash::Hash;

pub const BITMAP_PAGE: u32 = 512;
pub const DESKTOP_BITMAP_PAGES: usize = 2;
pub const WEB_BITMAP_PAGES: usize = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PageKind {
    Field,
    Bitmap,
}

impl PageKind {
    pub fn size(self) -> u32 {
        match self {
            Self::Field => PAGE,
            Self::Bitmap => BITMAP_PAGE,
        }
    }
}

/// Where a glyph's cell sits. Page indices are local to their kind.
/// Bounds are in ems from the glyph origin, including the cell's padding.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    pub kind: PageKind,
    pub page: u16,
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
    pub em: f32,
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Lookup {
    Ready(Place),
    Empty,
    Missing,
}

/// A rectangle for the renderer to write into its page texture.
pub struct Upload {
    pub kind: PageKind,
    pub page: u16,
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
    pub rgba: Vec<u8>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AtlasStats {
    pub glyphs: usize,
    /// Total allocated pages of both kinds.
    pub pages: usize,
    pub bitmap_pages: usize,
    pub plain: usize,
    pub evicted: u64,
}

enum Slot {
    Empty,
    Placed { place: Place, id: AllocId, used: u64, plain: bool },
}

struct CellData {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    bounds: [f32; 4],
    em: f32,
    plain: bool,
}

struct Storage<K> {
    kind: PageKind,
    soft_pages: usize,
    pages: Vec<AtlasAllocator>,
    slots: HashMap<K, Slot>,
    live: HashSet<K>,
    uploads: Vec<Upload>,
    tick: u64,
    evicted: u64,
}

impl<K: Copy + Eq + Hash> Storage<K> {
    fn new(kind: PageKind, soft_pages: usize) -> Self {
        Self {
            kind,
            soft_pages: soft_pages.max(1),
            pages: Vec::new(),
            slots: HashMap::new(),
            live: HashSet::new(),
            uploads: Vec::new(),
            tick: 0,
            evicted: 0,
        }
    }

    fn lookup(&mut self, key: K) -> Lookup {
        self.tick += 1;
        match self.slots.get_mut(&key) {
            None => Lookup::Missing,
            Some(Slot::Empty) => Lookup::Empty,
            Some(Slot::Placed { place, used, .. }) => {
                *used = self.tick;
                Lookup::Ready(*place)
            }
        }
    }

    fn insert(&mut self, key: K, cell: Option<CellData>) -> Lookup {
        if let Lookup::Ready(place) = self.lookup(key) {
            return Lookup::Ready(place);
        }
        let Some(CellData { width, height, rgba, bounds, em, plain }) = cell else {
            self.slots.insert(key, Slot::Empty);
            return Lookup::Empty;
        };
        let [left, top, right, bottom] = bounds;
        let (page, id, x, y) = self.allocate(width, height);
        let place = Place {
            kind: self.kind, page, x, y,
            width: width as u16, height: height as u16,
            em, left, top, right, bottom,
        };
        self.uploads.push(Upload {
            kind: self.kind, page, x, y, width: place.width, height: place.height, rgba,
        });
        self.slots.insert(key, Slot::Placed { place, id, used: self.tick, plain });
        Lookup::Ready(place)
    }

    fn try_page(page: &mut AtlasAllocator, n: usize, w: u32, h: u32) -> Option<(u16, AllocId, u16, u16)> {
        let allocation = page.allocate(size2(w as i32, h as i32))?;
        Some((n as u16, allocation.id, allocation.rectangle.min.x as u16, allocation.rectangle.min.y as u16))
    }

    fn add_page(&mut self, w: u32, h: u32) -> (u16, AllocId, u16, u16) {
        let size = self.kind.size() as i32;
        let n = self.pages.len();
        let mut page = AtlasAllocator::new(size2(size, size));
        let place = Self::try_page(&mut page, n, w, h).expect("an empty page holds a cell no larger than a page");
        self.pages.push(page);
        place
    }

    fn release(&mut self, key: K) -> Option<Place> {
        if let Some(Slot::Placed { place, id, .. }) = self.slots.remove(&key) {
            self.pages[usize::from(place.page)].deallocate(id);
            return Some(place);
        }
        None
    }

    fn allocate(&mut self, w: u32, h: u32) -> (u16, AllocId, u16, u16) {
        let found = self.pages.iter_mut().enumerate().find_map(|(n, page)| Self::try_page(page, n, w, h));
        if let Some(found) = found { return found; }
        if self.pages.len() < self.soft_pages {
            return self.add_page(w, h);
        }
        // Cap reached: free glyphs outside the live set, least recently used first.
        let mut victims: Vec<_> = self.slots.iter().filter_map(|(key, slot)| match slot {
            Slot::Placed { used, .. } if !self.live.contains(key) => Some((*used, *key)),
            _ => None,
        }).collect();
        victims.sort_unstable_by_key(|(used, _)| *used);
        for (_, victim) in victims {
            let place = self.release(victim).expect("victim has a placement");
            self.evicted += 1;
            let page = usize::from(place.page);
            if let Some(found) = Self::try_page(&mut self.pages[page], page, w, h) {
                return found;
            }
        }
        // Everything left is live, so add a page past the cap.
        self.add_page(w, h)
    }

    fn clear(&mut self) {
        self.pages.clear();
        self.slots.clear();
        self.uploads.clear();
    }
}

pub struct Atlas {
    field: Storage<GlyphKey>,
    bitmap: Storage<BitmapKey>,
    epoch: u64,
    fonts: u64,
}

impl Atlas {
    pub fn new(soft_pages: usize) -> Self {
        let bitmap_pages = if cfg!(target_arch = "wasm32") { WEB_BITMAP_PAGES } else { DESKTOP_BITMAP_PAGES };
        Self::with_bitmap_pages(soft_pages, bitmap_pages)
    }

    pub fn with_bitmap_pages(field_pages: usize, bitmap_pages: usize) -> Self {
        Self {
            field: Storage::new(PageKind::Field, field_pages),
            bitmap: Storage::new(PageKind::Bitmap, bitmap_pages),
            epoch: 0,
            fonts: font_epoch(),
        }
    }

    /// Changes only on reset or a font change. Callers can use it to discard stale jobs.
    /// A font change shows here at once, before the next mutation applies it.
    pub fn epoch(&self) -> u64 { self.epoch + u64::from(font_epoch() != self.fonts) }

    fn sync_fonts(&mut self) {
        let fonts = font_epoch();
        if fonts != self.fonts {
            self.clear(fonts);
        }
    }

    /// Marks the glyph as used.
    pub fn lookup(&mut self, key: GlyphKey) -> Lookup {
        self.sync_fonts();
        self.field.lookup(key)
    }

    pub fn insert(&mut self, key: GlyphKey, made: Made) -> Lookup {
        self.sync_fonts();
        let cell = match made {
            Made::Cell(Cell { width, height, rgba, em, left, top, plain })
                if valid_cell(width, height, PAGE, &rgba) => Some(CellData {
                    width, height, rgba, em, plain,
                    bounds: [left, top, left + width as f32 / em, top + height as f32 / em],
                }),
            _ => None,
        };
        self.field.insert(key, cell)
    }

    /// Marks the actual bitmap strike as used.
    pub fn lookup_bitmap(&mut self, key: BitmapKey) -> Lookup {
        self.sync_fonts();
        self.bitmap.lookup(key)
    }

    /// Pass `None` to remember an undecodable strike.
    pub fn insert_bitmap(&mut self, key: BitmapKey, cell: Option<BitmapCell>) -> Lookup {
        self.sync_fonts();
        let cell = cell.filter(|cell| {
            cell.width > 2 && cell.height > 2 && cell.strike == key.strike && cell.ppem != 0
                && valid_cell(cell.width, cell.height, MAX_CELL_SIDE, &cell.rgba)
        }).map(|cell| CellData {
            bounds: cell.padded_bounds(),
            width: cell.width,
            height: cell.height,
            rgba: cell.rgba,
            em: f32::from(cell.ppem),
            plain: false,
        });
        self.bitmap.insert(key, cell)
    }

    pub fn set_live(&mut self, live: HashSet<GlyphKey>) {
        self.sync_fonts();
        self.field.live = live;
    }

    pub fn protect_glyph(&mut self, key: GlyphKey) {
        self.sync_fonts();
        self.field.live.insert(key);
    }

    /// Protect a new target before allocation. Reconcile retired strikes with
    /// `set_live_bitmaps` after the retained draws have been rebuilt.
    pub fn protect_bitmap(&mut self, key: BitmapKey) {
        self.sync_fonts();
        self.bitmap.live.insert(key);
    }

    /// Publish the bitmap keys used by retained draws and pending work. Include the
    /// old strike until its last retained draw has switched. A replaced strike can
    /// then be released immediately. Glyphs that simply leave the board stay LRU.
    pub fn set_live_bitmaps(&mut self, live: HashSet<BitmapKey>) {
        self.sync_fonts();
        let previous = std::mem::take(&mut self.bitmap.live);
        let mut retired = previous.difference(&live).peekable();
        if retired.peek().is_some() {
            let live_glyphs: HashSet<_> = live.iter().map(|key| key.glyph).collect();
            for key in retired {
                if live_glyphs.contains(&key.glyph) {
                    self.bitmap.release(*key);
                }
            }
        }
        self.bitmap.live = live;
    }

    /// Drains the queued writes. A pending font change discards all old writes.
    pub fn take_uploads(&mut self) -> Vec<Upload> {
        self.sync_fonts();
        let mut uploads = std::mem::take(&mut self.field.uploads);
        uploads.append(&mut self.bitmap.uploads);
        uploads
    }

    pub fn pages(&self) -> usize { self.field.pages.len() + self.bitmap.pages.len() }

    /// Forgets every glyph and page (for example on a lost GPU context). Raises `epoch`.
    pub fn reset(&mut self) {
        let fonts = font_epoch();
        self.epoch += u64::from(fonts != self.fonts);
        self.clear(fonts);
        self.field.live.clear();
        self.bitmap.live.clear();
    }

    fn clear(&mut self, fonts: u64) {
        self.field.clear();
        self.bitmap.clear();
        self.fonts = fonts;
        self.epoch += 1;
    }

    pub fn stats(&self) -> AtlasStats {
        let placed = |s: &&Slot| matches!(s, Slot::Placed { .. });
        let plain = self.field.slots.values().filter(|s| matches!(s, Slot::Placed { plain: true, .. })).count();
        let glyphs = self.field.slots.values().filter(placed).count() + self.bitmap.slots.values().filter(placed).count();
        AtlasStats {
            glyphs,
            pages: self.pages(),
            bitmap_pages: self.bitmap.pages.len(),
            plain,
            evicted: self.field.evicted + self.bitmap.evicted,
        }
    }
}

fn valid_cell(width: u32, height: u32, limit: u32, rgba: &[u8]) -> bool {
    width > 0 && height > 0 && width <= limit && height <= limit && rgba.len() == (width * height * 4) as usize
}
