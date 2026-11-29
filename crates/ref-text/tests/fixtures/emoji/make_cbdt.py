"""Generate the original MiRef CBDT/CBLC fixture and pixel art (CC0-1.0)."""
from pathlib import Path

from make_sbix import be, collection, font_tables, large_art, small_art


def cmap(mapping):
    groups = b"".join(be("3I", cp, cp, gid) for cp, gid in sorted(mapping.items()))
    return be("4HI", 0, 1, 3, 10, 12) + be("HHIII", 12, 0, 16 + len(groups), 0, len(mapping)) + groups


def gsub():
    # DFLT liga: woman + ZWJ + laptop -> glyph 6.
    script = be("H4s7H", 1, b"DFLT", 8, 4, 0, 0, 0xFFFF, 1, 0)
    feature = be("H4s4H", 1, b"liga", 8, 0, 1, 0)
    ligature = be("4H", 6, 3, 5, 4)
    ligature_set = be("2H", 1, 4) + ligature
    subst = be("4H", 1, 8 + len(ligature_set), 1, 8) + ligature_set + be("3H", 1, 1, 3)
    lookup = be("6H", 1, 4, 4, 0, 1, 8) + subst
    return be("I3H", 0x10000, 10, 10 + len(script), 10 + len(script) + len(feature)) + script + feature + lookup


def bitmap_tables(strikes):
    cbdt = bytearray(be("HH", 3, 0))
    sizes = bytearray()
    tables = bytearray()
    for ppem_x, ppem_y, glyphs in strikes:
        records = bytearray()
        subtables = bytearray()
        for gid, fmt, metrics, art in glyphs:
            fixed_metrics = fmt == 19
            image = (b"" if fixed_metrics else metrics) + be("I", len(art)) + art
            records.extend(be("HHI", gid, gid, 8 * len(glyphs) + len(subtables)))
            subtables.extend(be("HHI", 2 if fixed_metrics else 1, fmt, len(cbdt)))
            subtables.extend(be("I", len(image)) + metrics if fixed_metrics else be("II", 0, len(image)))
            cbdt.extend(image)
        size_offset = 8 + 48 * len(strikes) + len(tables)
        sizes.extend(be("4I", size_offset, len(records) + len(subtables), len(glyphs), 0))
        sizes.extend(bytes(24))  # Horizontal and vertical line metrics.
        sizes.extend(be("HH4B", glyphs[0][0], glyphs[-1][0], ppem_x, ppem_y, 32, 1))
        tables.extend(records + subtables)
    return bytes(cbdt), be("HHI", 3, 0, len(strikes)) + sizes + tables


def small(x, y, width=2, height=2):
    return be("BBbbB", height, width, x, y, 5)


def big(x, y):
    return small(x, y) + be("bbB", 57, -71, 31)


mapping = {ord("❤"): 1, ord("⌚"): 2, ord("👩"): 3, ord("💻"): 4, 0x200D: 5, ord("A"): 7}
text = font_tables("MiRef CBDT Text", 8)
text[b"cmap"] = cmap(mapping)
# Give text glyphs a simple rectangle outline, with a short loca table.
rectangle = be("5h2H", 1, 0, 0, 500, 600, 3, 0) + bytes([1] * 4)
rectangle += be("8h", 0, 500, 0, -500, 0, 0, 600, 0)
text[b"glyf"] = rectangle * 7
text[b"loca"] = be("H", 0) + b"".join(be("H", i * len(rectangle) // 2) for i in range(8))
colour = font_tables("MiRef CBDT Fixture", 8)
colour[b"cmap"] = cmap(mapping)
colour[b"GSUB"] = gsub()
colour[b"hmtx"] = b"".join(be("Hh", advance, 0) for advance in (768, 768, 768, 768, 768, 0, 1024, 768))
colour[b"CBDT"], colour[b"CBLC"] = bitmap_tables([
    (16, 16, [(1, 17, small(-2, 3), small_art), (2, 18, big(1, -2), small_art),
              (3, 19, big(2, 5), small_art), (4, 17, small(0, 2), small_art), (6, 19, big(1, 4), small_art)]),
    (64, 32, [(1, 17, small(4, 6, width=3, height=1), large_art), (2, 17, small(0, 2), small_art[:-12])]),
])

Path(__file__).with_name("cbdt.ttc").write_bytes(collection([text, colour]))
