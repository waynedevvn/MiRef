"""Generate the original MiRef test collection and pixel art (CC0-1.0)."""
from pathlib import Path
from struct import pack, unpack
from zlib import compress, crc32


def be(fmt, *values):
    return pack(">" + fmt, *values)


def chunk(tag, data):
    return be("I", len(data)) + tag + data + be("I", crc32(tag + data))


def png(width, height, pixels):
    stride = 4 * width
    rows = b"".join(b"\0" + pixels[i:i + stride] for i in range(0, len(pixels), stride))
    return (b"\x89PNG\r\n\x1a\n"
            + chunk(b"IHDR", be("IIBBBBB", width, height, 8, 6, 0, 0, 0))
            + chunk(b"IDAT", compress(rows))
            + chunk(b"IEND", b""))


def record(x, y, tag, data):
    return be("hh", x, y) + tag + data


def strike(ppem, glyphs):
    data = bytearray(be("HH", ppem, 72))
    offset = 4 + 4 * (len(glyphs) + 1)
    for glyph in glyphs:
        data.extend(be("I", offset))
        offset += len(glyph)
    return data + be("I", offset) + b"".join(glyphs)


def names(family):
    entries = bytearray()
    strings = bytearray()
    for name_id, name in [(1, family), (2, "Regular"), (6, family.replace(" ", "") + "-Regular")]:
        data = name.encode("utf-16-be")
        entries.extend(be("6H", 3, 1, 0x409, name_id, len(data), len(strings)))
        strings.extend(data)
    return be("3H", 0, 3, 6 + len(entries)) + entries + strings


def font_tables(family, count):
    # PUA U+E000 upward maps to glyph IDs 1 through count - 1.
    cmap = be("HHHHI", 0, 1, 3, 10, 12) + be("HH6I", 12, 0, 28, 0, 1, 0xE000, 0xE000 + count - 2, 1)
    head = be("IIIIHH", 0x10000, 0x10000, 0, 0x5F0F3CF5, 0, 1024)
    head += be("QQ9h", 0, 0, 0, 0, 0, 0, 0, 8, 2, 0, 0)
    hhea = be("I3hH11hH", 0x10000, 800, -224, 0, 768, *([0] * 11), count)
    return {
        b"cmap": cmap,
        b"head": head,
        b"hhea": hhea,
        b"hmtx": be("Hh", 768, 0) * count,
        b"maxp": be("IH", 0x10000, count) + bytes(26),
        b"name": names(family),
        b"post": be("I", 0x30000) + bytes(28),
    }


def collection(faces):
    offsets = [20, 20 + 12 + 16 * len(faces[0])]
    data_start = offsets[1] + 12 + 16 * len(faces[1])
    directory = bytearray(b"ttcf" + be("4I", 0x10000, len(faces), *offsets))
    data = bytearray()
    for tables in faces:
        count = len(tables)
        power = 1 << (count.bit_length() - 1)
        directory.extend(be("I4H", 0x10000, count, 16 * power, power.bit_length() - 1, 16 * (count - power)))
        for tag, table in sorted(tables.items()):
            padded = table + bytes(-len(table) % 4)
            checksum = sum(unpack(">" + "I" * (len(padded) // 4), padded)) % (1 << 32)
            directory.extend(tag + be("3I", checksum, data_start + len(data), len(table)))
            data.extend(padded)
    return directory + data


small_art = png(2, 2, bytes([255, 0, 0, 255, 0, 200, 10, 128,
                             40, 10, 100, 0, 5, 15, 255, 255]))
large_art = png(3, 1, bytes([10, 20, 30, 255]) * 3)
small_glyphs = [
    b"",
    record(-2, -3, b"png ", small_art),
    record(1, 2, b"dupe", be("H", 1)),
    record(-1, 0, b"flip", be("H", 2)),
    record(0, 0, b"dupe", be("H", 5)),
    record(0, 0, b"flip", be("H", 4)),
    record(0, 0, b"png ", small_art[:-12]),  # Missing IEND.
    record(0, 0, b"png ", png(1025, 1, bytes(1025 * 4))),
    record(2, -5, b"png ", png(508, 254, bytes([100, 200, 0, 128]) * 508 * 254)),
    record(0, 0, b"png ", small_art[:-12]),
    record(0, 0, b"flip", be("H", 3)),
]
large_glyphs = [b""] * len(small_glyphs)
large_glyphs[1] = record(3, 4, b"png ", large_art)
large_glyphs[9] = record(3, 4, b"png ", large_art)
small = strike(16, small_glyphs)
large = strike(32, large_glyphs)
dummy = font_tables("MiRef Sbix Dummy", len(small_glyphs))
colour = font_tables("MiRef Sbix Fixture", len(small_glyphs))
colour[b"sbix"] = be("HHIII", 1, 1, 2, 16, 16 + len(small)) + small + large

if __name__ == "__main__":
    Path(__file__).with_name("sbix.ttc").write_bytes(collection([dummy, colour]))
