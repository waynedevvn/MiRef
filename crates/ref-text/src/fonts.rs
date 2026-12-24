//! Finds fonts: the bundled ones, then those installed on the machine.
use crate::{Style, emoji::BitmapStrikes};
use fontdb::{Database, Family, ID, Query, Source, Stretch, Style as Slant, Weight};
use harfrust::{Font, Tag, font::Blob};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

const REGULAR: &[u8] = include_bytes!("../fonts/OpenSans-Regular.ttf");
const BOLD: &[u8] = include_bytes!("../fonts/OpenSans-Bold.ttf");
/// PureRef ships Open Sans Light, Regular and Bold; Light keeps its 300-weight notes from turning Regular.
#[cfg(not(feature = "embed"))]
const LIGHT: &[u8] = include_bytes!("../fonts/OpenSans-Light.ttf");
#[cfg(feature = "embed")]
const LIGHT: &[u8] = REGULAR;
const BUNDLED: &str = "Open Sans";
/// Tried first for characters the chosen font lacks, before the other installed fonts.
const FALLBACKS: [&str; 8] = ["Noto Sans", "Segoe UI", "Arial", "Helvetica Neue", "Helvetica", "DejaVu Sans", "Liberation Sans", "Noto Sans Symbols"];

static NEXT_FACE_ID: AtomicU32 = AtomicU32::new(1);
static FONT_EPOCH: AtomicU64 = AtomicU64::new(0);

pub fn font_epoch() -> u64 { FONT_EPOCH.load(Ordering::Acquire) }

pub struct Face {
    pub font: Font,
    pub fake_bold: bool,
    pub fake_italic: bool,
    pub id: u32,
    pub(crate) bitmap_strikes: Option<Arc<BitmapStrikes>>,
}

type Key = (String, bool, bool, u16);

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum OutlineKey {
    Builtin(u8),
    Db { from_bundled: bool, id: ID, weight: Option<u16> },
}

#[derive(Default)]
struct Fonts {
    bundled: Database,
    system: Option<Database>,
    faces: HashMap<Key, Arc<Face>>,
    by_id: HashMap<(bool, ID, u16, bool), Arc<Face>>,
    base_fonts: HashMap<(bool, ID), (Font, Option<Arc<BitmapStrikes>>)>,
    system_data: HashMap<PathBuf, Blob>,
    outline_ids: HashMap<OutlineKey, u32>,
    order: Vec<ID>,
    covering: HashMap<(char, u16, bool, bool), Option<Arc<Face>>>,
    bitmap_faces: [Option<Vec<ID>>; 2],
}

fn store() -> &'static Mutex<Fonts> {
    static FONTS: OnceLock<Mutex<Fonts>> = OnceLock::new();
    FONTS.get_or_init(Mutex::default)
}

fn clean(name: &str) -> String {
    let name: String = name.chars().filter(|c| !matches!(c, '"' | '\\' | '\n' | '\r')).collect();
    let name = name.trim();
    if name.is_empty() || name.eq_ignore_ascii_case("OpenSans") { BUNDLED.into() } else { name.into() }
}

fn bundled(fonts: &mut Fonts, weight: u16, italic: bool) -> Arc<Face> {
    let (slot, data) = if weight >= 600 { (2u8, BOLD) } else if weight <= 350 { (0u8, LIGHT) } else { (1u8, REGULAR) };
    let id = fonts.outline_id(OutlineKey::Builtin(slot));
    let font = Font::new(data, 0).expect("the bundled font is valid");
    Arc::new(Face { font, fake_bold: false, fake_italic: italic, id, bitmap_strikes: None })
}

impl Fonts {
    fn outline_id(&mut self, key: OutlineKey) -> u32 {
        *self.outline_ids.entry(key).or_insert_with(|| NEXT_FACE_ID.fetch_add(1, Ordering::Relaxed))
    }

    fn database(&mut self) -> &Database {
        self.system.get_or_insert_with(|| {
            let mut db = Database::new();
            db.load_system_fonts();
            db
        })
    }

    fn open(&mut self, from_bundled: bool, id: ID, weight: u16, italic: bool) -> Option<Arc<Face>> {
        if let Some(face) = self.by_id.get(&(from_bundled, id, weight, italic)) { return Some(face.clone()); }
        let cached = self.base_fonts.get(&(from_bundled, id)).cloned();
        let db = if from_bundled { &self.bundled } else { self.database() };
        let info = db.face(id)?;
        let (real_weight, real_slant) = (info.weight.0, info.style);
        let (source, index) = db.face_source(id)?;
        let (base, bitmap_strikes) = if let Some(cached) = cached {
            cached
        } else {
            let data = match source {
                Source::Binary(data) | Source::SharedFile(_, data) => Blob::Shared(data),
                Source::File(path) => {
                    // One file can contain several faces (for example an Apple Emoji TTC).
                    if let Some(data) = self.system_data.get(&path) {
                        data.clone()
                    } else {
                        let data = Blob::from(std::fs::read(&path).ok()?);
                        self.system_data.insert(path, data.clone());
                        data
                    }
                }
            };
            let font = Font::new(data, index)?;
            let strikes = BitmapStrikes::new(&font).map(Arc::new);
            self.base_fonts.insert((from_bundled, id), (font.clone(), strikes.clone()));
            (font, strikes)
        };
        let wght = Tag::new(b"wght");
        let variable = base.axes().iter().any(|axis| axis.tag() == wght);
        let font = if variable {
            base.instance_builder().variations([(wght, f32::from(weight))]).build()
        } else {
            base
        };
        let face_id = self.outline_id(OutlineKey::Db {
            from_bundled,
            id,
            weight: variable.then_some(weight),
        });
        let face = Arc::new(Face {
            font,
            fake_bold: !variable && weight >= 600 && real_weight < 600,
            fake_italic: italic && real_slant == Slant::Normal,
            id: face_id,
            bitmap_strikes,
        });
        self.by_id.insert((from_bundled, id, weight, italic), face.clone());
        Some(face)
    }

    fn find(&mut self, family: &str, weight: u16, italic: bool) -> Option<Arc<Face>> {
        let query = Query {
            families: &[Family::Name(family)],
            weight: Weight(weight),
            stretch: Stretch::Normal,
            style: if italic { Slant::Italic } else { Slant::Normal },
        };
        if let Some(id) = self.bundled.query(&query) {
            return self.open(true, id, weight, italic);
        }
        let id = self.database().query(&query)?;
        self.open(false, id, weight, italic)
    }

    /// Installed faces in a fixed order: the usual fallback families, then upright regular faces by name.
    fn search_order(&mut self) -> Vec<ID> {
        if self.order.is_empty() {
            let mut faces: Vec<_> = self.database().faces().map(|f| {
                let name = f.families.first().map_or(String::new(), |n| n.0.clone());
                let rank = FALLBACKS.iter().position(|n| n.eq_ignore_ascii_case(&name)).unwrap_or(FALLBACKS.len());
                let plain = f.style == Slant::Normal && f.weight == Weight::NORMAL;
                (rank, !plain, name, f.post_script_name.clone(), f.id)
            }).collect();
            faces.sort_by(|a, b| (a.0, a.1, &a.2, &a.3).cmp(&(b.0, b.1, &b.2, &b.3)));
            self.order = faces.into_iter().map(|f| f.4).collect();
        }
        self.order.clone()
    }

    fn bitmap_ids(&mut self, from_bundled: bool) -> Vec<ID> {
        let slot = usize::from(from_bundled);
        if let Some(ids) = &self.bitmap_faces[slot] {
            return ids.clone();
        }
        let ids = if from_bundled {
            self.bundled.faces().map(|face| face.id).collect()
        } else {
            self.search_order()
        };
        let db = if from_bundled { &self.bundled } else { self.database() };
        let ids: Vec<_> = ids.into_iter().filter(|&id| {
            db.with_face_data(id, |data, index| {
                ttf_parser::RawFace::parse(data, index).is_ok_and(|face| has_bitmap_tables(&face))
            }) == Some(true)
        }).collect();
        self.bitmap_faces[slot] = Some(ids.clone());
        ids
    }
}

fn has_bitmap_tables(face: &ttf_parser::RawFace<'_>) -> bool {
    let has = |tag| face.table(ttf_parser::Tag::from_bytes(tag)).is_some();
    has(b"sbix") || (has(b"CBLC") && has(b"CBDT"))
}

pub(crate) fn bitmap_face(face: &Face) -> bool {
    face.bitmap_strikes.is_some()
}

/// Try registered then installed bitmap faces. Open each at its intrinsic style.
pub(crate) fn emoji_face(ch: char, supports: impl Fn(&Face) -> bool) -> Option<Arc<Face>> {
    let mut fonts = store().lock().expect("the font store is usable");
    for from_bundled in [true, false] {
        for id in fonts.bitmap_ids(from_bundled) {
            if let Some(face) = fonts.open(from_bundled, id, 400, false)
                && face.font.charmap().map_unicode(ch).is_some()
                && supports(&face)
            {
                return Some(face);
            }
        }
    }
    None
}

/// Adds a font the app ships (for example its UI faces) to the families the canvas can name.
/// Bundled faces are searched before any system-installed fonts so rendering is identical across OSes.
pub fn add_font(data: Vec<u8>) {
    let mut fonts = store().lock().expect("the font store is usable");
    fonts.bundled.load_font_data(data);
    fonts.faces.clear(); fonts.by_id.clear(); fonts.order.clear(); fonts.covering.clear();
    fonts.bitmap_faces[1] = None;
    crate::shape::clear_cache();
    FONT_EPOCH.fetch_add(1, Ordering::Release);
}

pub fn face(style: &Style) -> Arc<Face> {
    let family = clean(&style.family);
    let bold = style.weight >= 600;
    let key = (family.clone(), bold, style.italic, style.weight);
    let mut fonts = store().lock().expect("the font store is usable");
    if let Some(face) = fonts.faces.get(&key) { return face.clone(); }
    let found = if family == BUNDLED { None } else { fonts.find(&family, style.weight, style.italic) };
    let face = found.unwrap_or_else(|| bundled(&mut fonts, style.weight, style.italic));
    fonts.faces.insert(key, face.clone());
    face
}

/// An installed font holding a character the chosen font lacks.
pub fn covering(ch: char, style: &Style) -> Option<Arc<Face>> {
    covering_with(ch, style, false)
}

pub(crate) fn covering_text(ch: char, style: &Style) -> Option<Arc<Face>> {
    covering_with(ch, style, true)
}

fn covering_with(ch: char, style: &Style, text_only: bool) -> Option<Arc<Face>> {
    let key = (ch, style.weight, style.italic, text_only);
    let mut fonts = store().lock().expect("the font store is usable");
    if let Some(found) = fonts.covering.get(&key) { return found.clone(); }
    let has_char = |db: &Database, id| db.with_face_data(id, |data, index| {
        ttf_parser::Face::parse(data, index).is_ok_and(|face| {
            (!text_only || !has_bitmap_tables(face.raw_face())) && face.glyph_index(ch).is_some()
        })
    }) == Some(true);
    let bundled_hit = fonts.bundled.faces().map(|f| f.id).find(|&id| has_char(&fonts.bundled, id));
    let found = if let Some(id) = bundled_hit {
        fonts.open(true, id, style.weight, style.italic)
    } else {
        let hit = fonts.search_order().into_iter().find(|&id| has_char(fonts.database(), id));
        hit.and_then(|id| fonts.open(false, id, style.weight, style.italic))
    };
    fonts.covering.insert(key, found.clone());
    found
}

/// Family names of the fonts installed on this machine, sorted by name (case-insensitive) and
/// without duplicates. Enumerating the system database is slow, so the first call starts a
/// background thread and returns `None`; ask again later (the list never changes afterwards).
/// Targets without a system font directory (web) always answer `None`.
pub fn installed_families() -> Option<Arc<Vec<String>>> {
    static LIST: OnceLock<Arc<Vec<String>>> = OnceLock::new();
    #[cfg(not(target_arch = "wasm32"))]
    {
        use std::sync::atomic::AtomicBool;
        static STARTED: AtomicBool = AtomicBool::new(false);
        if LIST.get().is_none() && !STARTED.swap(true, Ordering::AcqRel) {
            std::thread::spawn(|| {
                let mut db = Database::new();
                db.load_system_fonts();
                let _ = LIST.set(Arc::new(family_names(&db)));
            });
        }
    }
    LIST.get().cloned()
}

fn family_names(db: &Database) -> Vec<String> {
    let mut names: Vec<String> = db
        .faces()
        .filter_map(|face| face.families.first().map(|(name, _)| name.trim().to_owned()))
        .filter(|name| !name.is_empty() && !name.starts_with('.'))
        .collect();
    names.sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()).then_with(|| a.cmp(b)));
    names.dedup();
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    fn style(family: &str) -> Style {
        Style { family: family.into(), size: 20., weight: 400, italic: false, spacing: 0. }
    }

    #[test]
    fn family_names_are_sorted_and_unique() {
        let mut db = Database::new();
        db.load_font_data(REGULAR.to_vec());
        db.load_font_data(BOLD.to_vec());
        assert_eq!(family_names(&db), vec!["Open Sans".to_owned()]);
    }

    #[test]
    fn an_installed_family_resolves_to_its_own_face() {
        let mut db = Database::new();
        db.load_system_fonts();
        let Some(name) = family_names(&db).into_iter().find(|n| n != BUNDLED && n != "Plus Jakarta Sans") else {
            return; // no system fonts on this machine
        };
        let own = face(&style(&name));
        let bundled_face = face(&style(BUNDLED));
        assert_ne!(own.id, bundled_face.id, "{name} should not fall back to the bundled font");
    }

    #[test]
    fn a_missing_family_falls_back_to_the_bundled_font() {
        let missing = face(&style("No Such Family Zq"));
        assert_eq!(missing.id, face(&style(BUNDLED)).id);
    }
}
