# PureRef format notes

Everything marked **confirmed** was checked against a real PureRef 2.1.3 board
and its PNG export (render one with
`cargo run -p ref-pur --example render -- board.pur out.png`). The board itself is
private and not part of this repository.

## PureRef 2.x: an SQLite database with a swapped header (confirmed)

A 2.x `.pur` is an SQLite 3 database (page size 4096 in the fixture) whose
first 108 bytes (the 100-byte SQLite header + the 8-byte b-tree header of
page 1) were moved to the **end of the file** and replaced by a Qt header:

| offset | type | value in fixture |
|---|---|---|
| 0 | QString (u32 byte length + UTF-16BE) | `"2.1"` (file format) |
| 10 | u16 | 0 |
| 12 | u16 | 0 |
| 14 | u64 | offset of the moved SQLite header = file length − 108 |
| 22 | QString | `"2.1.3"` (app version) |
| 36 | QString | 32 hex chars, an MD5 (input not identified; not needed to read) |

Reading = `tail[off..] ++ data[(len-off)..off]` → a normal SQLite file.
Detection: the u64 after the first QString + two u16 points at
`"SQLite format 3\0"` and the tail is shorter than one page.

The earlier signature scan (111 "images") was wrong: it cut PNG/JPEG streams
that cross SQLite page boundaries (overflow pages interleave 4-byte page
pointers into BLOBs), giving "Corrupt deflate stream" etc. Through SQLite
all 105 stored images (79 PNG + 26 JPEG) decode fully.

### Tables

```
images(id, source_type, origin, source, format 'PNG'|'JPG', checksum md5, data BLOB, width, height)
metadata(id, scene_rect, application_version, view_transform, thumbnail, horizontal_scroll,
         vertical_scroll, last_save_path, last_load_path, last_load_checksum, saved)
items(parent, id, name, transform, sort_order, z REAL, opacity REAL, locked, comment)
items_images(image → images.id, playback_speed, id → items.id, playback_state,
             image_transform, image_bounds, playback_frame, flags)
items_notes(text_color, id, fixed_size, background_color, text, style)
items_groups(id, background_color, lock_mode)
items_drawings(id, strokes)          -- empty in the fixture, not read
```

Every scene item has one `items` row plus one row in the table of its kind.
`items.parent` is the group id, `-1` for top level. One stored image can be
used by many items (fixture: 205 image items over 105 images).

### Byte columns (confirmed)

Columns declared BLOB except `images.data` are stored as **TEXT** holding the
bytes as Latin-1 code points (so 0xF0 is `C3 B0` on disk). Map each char back
to one byte. The bytes are a Qt `QVariant` stream (big-endian):

* u32 type id, u8 null flag, then the value.
* type `80` = QTransform (Qt 6): 9 f64 `m11 m12 m13 m21 m22 m23 dx dy m33`.
  Maps `(x, y) → (m11·x + m21·y + dx, m12·x + m22·y + dy)`.
* type `22` = QSizeF: 2 f64 `w h`.
* type `0x400` (user type): u32 length + type name with trailing NUL, then the
  type's own stream. Seen: `QPainterPath`, `BigRational`.
* QPainterPath: u32 element count, per element i32 kind (0 MoveTo, 1 LineTo,
  2 CurveTo, 3 CurveToData) + f64 x + f64 y, then i32 fill rule (+ padding).

### Geometry (confirmed against the overview export, pixel-exact)

* `items.transform`: item → parent. World = child ∘ parent ∘ … (Qt
  `sceneTransform`). Groups carry a transform too.
* `items_images.image_transform`: image pixels → item local. Always
  `translate(-w/2, -h/2)` in the fixture (image centred on the item origin).
* `items_images.image_bounds`: QPainterPath crop in item-local coordinates
  (after `image_transform`). A 5-point closed rectangle when uncropped or
  rect-cropped. Non-rectangular paths are read as their bounding box with a
  warning.
* `items_images.flags`: bit `0x2` = grayscale (confirmed: the VALUE copy in
  "Value & Contrast" has 3, the COLOR copy 1). Bit `0x1` is set on photos and
  clear on the 8×8 colour swatches — probably smooth filtering (unconfirmed,
  ignored).
* Groups: `items_groups.background_color` stores `#AARRGGBB` or empty. Alpha `00` means no fill.
* Notes: `items_notes.fixed_size` = QSizeF box size; `(-1, -1)` = auto size
  (no wrap, natural box). The item origin is the **centre** of that box
  (confirmed: titles left-align with panel edges). The text sits inside a
  4 px Qt document margin (`PurText.padding`), so the wrap width is
  `w − 8`; when the wrapped text is taller than `h` the box grows (seen:
  SOK board notes with `h` 71 holding three lines). `text_color` /
  `background_color` are `#AARRGGBB` or empty; alpha `00` = no fill.
  `style` (0/1) is not understood and ignored. The note transform scale
  multiplies fonts, margins and the box.
* Note text is Qt rich text HTML (`white-space: pre-wrap` blocks):
  whitespace between `<p>`/`<li>` blocks is markup only. Read per run:
  `font-size` (px/pt/keywords), `color`, `font-weight` (100–900),
  `font-style`, `text-decoration: underline`, `background-color`
  (highlight; `transparent` = none), `letter-spacing`, `font-family` (first
  name). Per paragraph: `align=` / `text-align`, `margin-top/bottom` (Qt
  collapses touching margins: max), `-qt-block-indent` and list indent (40 px
  steps), `line-height: N%`. `<br />` inside an empty paragraph
  (`-qt-paragraph-type:empty`) is a placeholder, not a line. `<li>` gets a
  `• ` / `N. ` marker; Qt sometimes writes two `style` attributes on one tag.
* `items.z`: stacking among siblings (1…n). A child paints above its parent.
  `sort_order` is a QVariant<BigRational>: in the fixture always an integer
  equal to `z` (numerator limb `z`, denominator 1), so we use `z`. Global
  order = depth-first walk, siblings by `z`.
* Groups: `background_color` `#ff171717` on the six top-level sheets, but the
  visible panels/frames are separate 8×8 swatch images stretched by their
  transform (e.g. "sheet frame" 8×8 × (800, 450)).
* Not read: `opacity` (all 1.0), `locked`, `comment`, playback fields,
  drawings, groups as such (flattened), metadata view.

### Mapping to `PurImage`

`pix = image_transform ∘ world`. Its linear part is decomposed as
`R(rotation)·diag(scale_x, scale_y)` (mirror reported as negative `scale_x`;
skew ⇒ `placed=false` + warning). Crop = image_bounds mapped back to pixels,
normalised. `x, y` = world top-left of the unrotated cropped box, i.e.
`pix(crop centre) − (crop_w·|sx|, crop_h·|sy|)/2` — the MiRef convention.
Non-uniform scale is kept; the app resamples such images (it has one scale).

`PurText`: `x, y` = top-left of the note box, `w, h` = box size, `size` =
dominant (most characters) font size × scale, `color` = dominant colour,
`runs` / `paras` = the styles above (sizes × scale), `padding` = 4 × scale.
The 1.x writer keeps plain text, dominant size/colour and background only
(1.x has no rich text slot that is confirmed).

## PureRef 1.x (after FyorDev/PureRef-format; written by `write`)

QDataStream, big-endian:

1. Header, 224 bytes: QString version (`"1.10"`), u16 item count, u16 image
   item count, u64 offset of the reference table, QString at 24 (`"1.11.1"`,
   required to start `0000000C 0031 002E`), QString at 40 = MD5 hex (UTF-16BE)
   of bytes `108..EOF`, u32 id counter at 108, f64×4 canvas rect at 112, f64
   zoom at 144 and 176, f64 1.0 at 208, i32 view x/y at 216.
2. Images: raw PNGs (end found by walking chunks to IEND). After a PNG, one
   4-byte entry per extra item using it (value = owner item id).
3. Items: u64 end offset, QString `"GraphicsImageItem"` / `"GraphicsTextItem"`.
   Image: source, name, f64 1.0, matrix (6 f64: m11 m12 0 m21 m22 0), f64 x,
   f64 y, f64 1.0, u32 id, f64 z, matrix before crop, f64 crop x/y/scale,
   u32 n + n×(u32 kind, f64 x, f64 y) crop polygon in centred image coords,
   f64 0, u32 1, u8 0, i64 −1, u32 text children. Text: QString text, matrix,
   x, y, f64 1.0, u32 id, f64 z, colour (u8 1=RGB/2=HSV, u16 alpha, u16 r g b),
   2 bytes, background colour, 2 bytes, u32 children.
4. QString folder, then per image item: u32 id, u64 start, u64 end of its PNG
   (or of its 4-byte duplicate entry).

Writer choices (unconfirmed against PureRef.app, which is not run in tests):
non-PNG images are re-encoded as PNG; grayscale is baked into the pixels (1.x
has no flag); text font size = 16 px × matrix scale and text x/y = box
top-left; identical images are stored once. `write → read` round-trips
images (pixels), transforms, crops, z and texts (tested).
