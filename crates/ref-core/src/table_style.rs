//! Alternating colour styles, custom saved styles, cell style resolution, and cell hit-testing for tables.
use crate::i18n::tr_key;
use ref_editor::{Node, TableStyle};
use serde::{Deserialize, Serialize};

/// Default border colour for unstyled tables.
pub const DEFAULT_BORDER: &str = "#cfd6e2";
/// Default header fill for unstyled tables.
pub const DEFAULT_HEADER: &str = "#eef2f7";
/// Default body fill for unstyled tables.
pub const DEFAULT_BAND1: &str = "#ffffff";
/// Default second alternating row fill when starting a custom style from an unstyled table.
pub const DEFAULT_BAND2: &str = "#f4f6f9";
/// Default footer fill when starting a custom style from an unstyled table.
pub const DEFAULT_FOOTER: &str = "#e5eaf2";
/// Dark ink used on light cell fills.
pub const INK_DARK: &str = "#202936";
/// Light ink used on dark cell fills.
pub const INK_LIGHT: &str = "#f3f5fa";
/// Maximum number of per-user saved custom table styles.
pub const MAX_CUSTOM_STYLES: usize = 48;

/// Built-in Google Sheets–style alternating colour preset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Preset {
    /// Stable slug identifier.
    pub id: &'static str,
    /// Translatable display name (`tr_key`).
    pub name: &'static str,
    /// Header row background (`#rrggbb`).
    pub header: &'static str,
    /// First alternating body row (`#rrggbb`).
    pub band1: &'static str,
    /// Second alternating body row (`#rrggbb`).
    pub band2: &'static str,
    /// Footer row background (`#rrggbb`).
    pub footer: &'static str,
    /// Cell border colour (`#rrggbb`).
    pub border: &'static str,
}

impl Preset {
    /// Convert this preset into a [`TableStyle`] stored on a table item.
    pub fn to_table_style(self, footer_row: bool) -> TableStyle {
        TableStyle {
            header: self.header.into(),
            band1: self.band1.into(),
            band2: self.band2.into(),
            footer: Some(self.footer.into()),
            border: self.border.into(),
            footer_row,
        }
    }
}

/// Twelve ready-made alternating colour styles with light, text-friendly bands.
pub const PRESETS: [Preset; 12] = [
    Preset {
        id: "grey",
        name: tr_key("Grey"),
        header: "#788292",
        band1: "#ffffff",
        band2: "#f3f5f8",
        footer: "#e2e6ed",
        border: "#cfd6e2",
    },
    Preset {
        id: "blue",
        name: tr_key("Blue"),
        header: "#4a86e8",
        band1: "#ffffff",
        band2: "#e8f0fe",
        footer: "#c9daf8",
        border: "#b8cef4",
    },
    Preset {
        id: "green",
        name: tr_key("Green"),
        header: "#34a853",
        band1: "#ffffff",
        band2: "#e6f4ea",
        footer: "#ceead6",
        border: "#b7dfbe",
    },
    Preset {
        id: "orange",
        name: tr_key("Orange"),
        header: "#f57c00",
        band1: "#ffffff",
        band2: "#fef3e6",
        footer: "#fce1c3",
        border: "#f4cca0",
    },
    Preset {
        id: "red",
        name: tr_key("Red"),
        header: "#e06666",
        band1: "#ffffff",
        band2: "#fce8e6",
        footer: "#f6cbc7",
        border: "#eab3ae",
    },
    Preset {
        id: "purple",
        name: tr_key("Purple"),
        header: "#8e7cc3",
        band1: "#ffffff",
        band2: "#f3eefb",
        footer: "#dfd5f2",
        border: "#cbbde8",
    },
    Preset {
        id: "teal",
        name: tr_key("Teal"),
        header: "#26a69a",
        band1: "#ffffff",
        band2: "#e4f5f3",
        footer: "#c3e8e4",
        border: "#a6dcd6",
    },
    Preset {
        id: "yellow",
        name: tr_key("Yellow"),
        header: "#f1c232",
        band1: "#ffffff",
        band2: "#fef9e6",
        footer: "#fcedb8",
        border: "#ebd794",
    },
    Preset {
        id: "cyan",
        name: tr_key("Cyan"),
        header: "#45818e",
        band1: "#ffffff",
        band2: "#e6f2f5",
        footer: "#c8e0e6",
        border: "#accdd6",
    },
    Preset {
        id: "indigo",
        name: tr_key("Indigo"),
        header: "#5c6bc0",
        band1: "#ffffff",
        band2: "#eceefb",
        footer: "#d1d6f3",
        border: "#b8bfe9",
    },
    Preset {
        id: "pink",
        name: tr_key("Pink"),
        header: "#d86c9a",
        band1: "#ffffff",
        band2: "#fcebf2",
        footer: "#f6d0e0",
        border: "#eab6cc",
    },
    Preset {
        id: "brown",
        name: tr_key("Brown"),
        header: "#8d6e63",
        band1: "#ffffff",
        band2: "#f4efed",
        footer: "#e2d6d1",
        border: "#d0bfb8",
    },
];

/// A user-saved custom table colour style persisted in per-user preferences (`settings.json`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedTableStyle {
    /// Stable identifier within the user's saved styles list.
    pub id: String,
    /// Display name shown in the style picker tooltip/label.
    pub name: String,
    /// Header row background (`#rrggbb`).
    pub header: String,
    /// First alternating body row (`#rrggbb`).
    pub band1: String,
    /// Second alternating body row (`#rrggbb`).
    pub band2: String,
    /// Optional footer row background (`#rrggbb`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub footer: Option<String>,
    /// Cell grid border colour (`#rrggbb`).
    pub border: String,
}

impl SavedTableStyle {
    /// Convert this saved custom style into a [`TableStyle`] for a board table item.
    pub fn to_table_style(&self, footer_row: bool) -> TableStyle {
        TableStyle {
            header: self.header.clone(),
            band1: self.band1.clone(),
            band2: self.band2.clone(),
            footer: self.footer.clone(),
            border: self.border.clone(),
            footer_row,
        }
    }

    /// Normalize and validate all fields of a saved style, returning `None` if invalid.
    pub fn normalize(mut self) -> Option<Self> {
        self.id = self.id.trim().to_owned();
        if self.id.is_empty()
            || self.id.len() > 64
            || !self.id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return None;
        }
        self.name = self.name.trim().chars().take(60).collect();
        if self.name.is_empty() {
            self.name = self.id.clone();
        }
        self.header = normalize_hex(&self.header)?;
        self.band1 = normalize_hex(&self.band1)?;
        self.band2 = normalize_hex(&self.band2)?;
        self.border = normalize_hex(&self.border)?;
        self.footer = match self.footer {
            Some(ref raw) if !raw.trim().is_empty() => Some(normalize_hex(raw)?),
            _ => None,
        };
        Some(self)
    }
}

/// Look up a built-in preset by slug id.
pub fn preset_by_id(id: &str) -> Option<&'static Preset> {
    PRESETS.iter().find(|p| p.id == id)
}

/// Normalize `#rgb` or `#rrggbb` into lowercase `#rrggbb`.
pub fn normalize_hex(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let hex = trimmed.strip_prefix('#').unwrap_or(trimmed);
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    match hex.len() {
        6 => Some(format!("#{}", hex.to_ascii_lowercase())),
        3 => {
            let mut out = String::with_capacity(7);
            out.push('#');
            for b in hex.bytes() {
                let c = (b as char).to_ascii_lowercase();
                out.push(c);
                out.push(c);
            }
            Some(out)
        }
        _ => None,
    }
}

/// Perceived luminance in `0..=255` for a `#rrggbb` colour string.
pub fn luma_hex(value: &str) -> f64 {
    let hex = value.trim().strip_prefix('#').unwrap_or(value.trim());
    if hex.len() < 6 {
        return 255.;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).unwrap_or(255) as f64;
    let g = u8::from_str_radix(&hex[2..4], 16).unwrap_or(255) as f64;
    let b = u8::from_str_radix(&hex[4..6], 16).unwrap_or(255) as f64;
    0.299 * r + 0.587 * g + 0.114 * b
}

/// Contrasting text ink (`#202936` or `#f3f5fa`) for a cell background hex colour.
pub fn ink_for_fill(fill: &str) -> &'static str {
    if luma_hex(fill) > 140. { INK_DARK } else { INK_LIGHT }
}

/// Effective [`TableStyle`] for a table item, falling back to its base fill/stroke defaults when unstyled.
pub fn effective_style(item: &Node) -> TableStyle {
    if let Some(style) = &item.table_style {
        return style.clone();
    }
    let band1 = normalize_hex(&item.fill).unwrap_or_else(|| DEFAULT_BAND1.into());
    let border = normalize_hex(&item.stroke).unwrap_or_else(|| DEFAULT_BORDER.into());
    TableStyle {
        header: DEFAULT_HEADER.into(),
        band1,
        band2: DEFAULT_BAND2.into(),
        footer: Some(DEFAULT_FOOTER.into()),
        border,
        footer_row: false,
    }
}

/// Whether `style` matches a preset's palette colours (ignoring `footer_row`).
pub fn matches_preset(style: &TableStyle, preset: &Preset) -> bool {
    style.header.eq_ignore_ascii_case(preset.header)
        && style.band1.eq_ignore_ascii_case(preset.band1)
        && style.band2.eq_ignore_ascii_case(preset.band2)
        && style.border.eq_ignore_ascii_case(preset.border)
}

/// Whether `style` matches a saved custom style's palette colours (ignoring `footer_row`).
pub fn matches_saved(style: &TableStyle, saved: &SavedTableStyle) -> bool {
    style.header.eq_ignore_ascii_case(&saved.header)
        && style.band1.eq_ignore_ascii_case(&saved.band1)
        && style.band2.eq_ignore_ascii_case(&saved.band2)
        && style.border.eq_ignore_ascii_case(&saved.border)
}

/// Apply a [`TableStyle`] onto a table item, updating `fill` and `stroke` so older peers and previews stay consistent.
pub fn apply_style(item: &mut Node, style: TableStyle) {
    let was_unstyled = item.table_style.is_none();
    item.fill = style.band1.clone();
    item.stroke = style.border.clone();
    item.table_style = Some(style);
    if was_unstyled
        && let Some(table) = &mut item.table
        && !table.header_row
    {
        table.header_row = true;
    }
}

/// Resolved visual appearance of one table cell, shared by canvas rendering and the in-place editor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedCellStyle {
    /// Cell background fill (`#rrggbb`).
    pub fill: String,
    /// Contrasting text colour (`#rrggbb`).
    pub ink: String,
    /// Cell border colour (`#rrggbb`).
    pub border: String,
    /// Whether the cell text uses semibold header/footer weight.
    pub bold: bool,
    /// Whether this cell is in the header row or header column.
    pub is_header: bool,
    /// Whether this cell is in the footer row.
    pub is_footer: bool,
}

/// Resolve the exact fill, text ink, border, and weight for cell `(r, c)` of a table item.
pub fn resolve_cell_style(item: &Node, r: usize, c: usize) -> ResolvedCellStyle {
    let Some(table) = &item.table else {
        let fill = normalize_hex(&item.fill).unwrap_or_else(|| DEFAULT_BAND1.into());
        let border = normalize_hex(&item.stroke).unwrap_or_else(|| DEFAULT_BORDER.into());
        let ink = ink_for_fill(&fill).into();
        return ResolvedCellStyle { fill, ink, border, bold: false, is_header: false, is_footer: false };
    };
    let is_header_row = table.header_row && r == 0;
    let footer_on = item.table_style.as_ref().is_some_and(|s| s.footer_row);
    let is_footer_row = footer_on && table.rows.len() > 1 && r + 1 == table.rows.len() && !is_header_row;
    let is_header_col = table.header_col && c == 0 && !is_header_row && !is_footer_row;
    let is_header = is_header_row || is_header_col;
    let bold = is_header || is_footer_row;

    let border = item
        .table_style
        .as_ref()
        .map_or_else(|| DEFAULT_BORDER.into(), |s| s.border.clone());

    let explicit_fill = table
        .rows
        .get(r)
        .and_then(|row| row.get(c))
        .and_then(|cell| cell.fill.as_deref())
        .and_then(normalize_hex);

    let fill = if let Some(custom) = explicit_fill {
        custom
    } else if let Some(style) = &item.table_style {
        if is_header_row {
            style.header.clone()
        } else if is_footer_row {
            style.footer.clone().unwrap_or_else(|| style.header.clone())
        } else if is_header_col {
            style.footer.clone().unwrap_or_else(|| style.band2.clone())
        } else {
            let body_row = r.saturating_sub(usize::from(table.header_row));
            if body_row % 2 == 0 {
                style.band1.clone()
            } else {
                style.band2.clone()
            }
        }
    } else if is_header {
        DEFAULT_HEADER.into()
    } else {
        DEFAULT_BAND1.into()
    };

    let ink = ink_for_fill(&fill).into();
    ResolvedCellStyle { fill, ink, border, bold, is_header, is_footer: is_footer_row }
}

/// Geometry shared by the canvas table and its inline editor, in world units.
#[derive(Debug, Clone, Copy)]
pub struct CellLayout {
    pub padding: f64,
    pub line_height: f64,
    pub ascent: f64,
    pub dot_size: f64,
    pub dot_line_height: f64,
    pub status_width: f64,
}

impl CellLayout {
    pub fn new(font_size: f64, bold: bool) -> Self {
        let scale = (font_size / 16.).max(0.25);
        let metrics = ref_text::line_metrics(&ref_text::Style {
            family: "Open Sans".into(), size: font_size, weight: if bold { 600 } else { 400 },
            italic: false, spacing: 0.,
        });
        Self {
            padding: 8. * scale,
            line_height: metrics.ascent + metrics.descent,
            ascent: metrics.ascent,
            dot_size: scale * f64::from(crate::theme::TABLE_STATUS_DOT_SIZE),
            dot_line_height: font_size * 1.32,
            status_width: scale * f64::from(crate::theme::TABLE_STATUS_GAP),
        }
    }

    pub fn text_origin(self, status: bool) -> [f64; 2] {
        [self.padding + if status { self.status_width } else { 0. }, self.padding]
    }

    pub fn dot_center(self) -> [f64; 2] {
        [self.padding + self.dot_size / 2., self.padding + self.dot_line_height / 2.]
    }
}

/// Height of the optional table title strip in world units (zero when `item.name` is empty).
/// A titled table's whole spare height is its title strip, so the rows always end at the item
/// box's bottom edge (old boards stored a taller title area than `32 * scale`).
pub fn title_height(item: &Node) -> f64 {
    let Some(table) = &item.table else { return 0. };
    let rows_h: f64 = table.heights.iter().sum();
    if !item.name.is_empty() && item.height > rows_h + 4. {
        item.height - rows_h
    } else {
        0.
    }
}

/// Return the `(row, col)` cell index under a world point inside a table, if any.
pub fn hit_cell(item: &Node, world: [f64; 2]) -> Option<(usize, usize)> {
    let table = item.table.as_ref()?;
    if table.columns.is_empty() || table.heights.is_empty() {
        return None;
    }
    let (lx, ly) = if item.rotation == 0. {
        (world[0] - item.x, world[1] - item.y)
    } else {
        let cx = item.x + item.width / 2.;
        let cy = item.y + item.height / 2.;
        let dx = world[0] - cx;
        let dy = world[1] - cy;
        let (s, c) = (-item.rotation.to_radians()).sin_cos();
        (dx * c - dy * s + item.width / 2., dx * s + dy * c + item.height / 2.)
    };
    let lx = if item.flip_x { item.width - lx } else { lx };
    let ly = if item.flip_y { item.height - ly } else { ly };
    let title_h = title_height(item);
    if lx < 0. || ly < title_h {
        return None;
    }
    let mut x = 0.;
    let mut hit_col = None;
    for (c, &w) in table.columns.iter().enumerate() {
        if lx <= x + w {
            hit_col = Some(c);
            break;
        }
        x += w;
    }
    let mut y = title_h;
    let mut hit_row = None;
    for (r, &h) in table.heights.iter().enumerate() {
        if ly <= y + h {
            hit_row = Some(r);
            break;
        }
        y += h;
    }
    Some((hit_row?, hit_col?))
}

#[cfg(test)]
mod title_tests {
    use super::title_height;
    use crate::fixtures;

    #[test]
    fn title_strip_is_all_the_height_above_the_rows() {
        let mut t = fixtures::board_items().into_iter().find(|i| i.table.is_some()).unwrap();
        let rows: f64 = t.table.as_ref().unwrap().heights.iter().sum();
        assert!((t.height - rows - title_height(&t)).abs() < 1e-9, "rows end at the box bottom");
        t.name.clear();
        assert_eq!(title_height(&t), 0.);
    }
}
