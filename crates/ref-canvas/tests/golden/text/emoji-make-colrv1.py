"""Build the original COLR v1 fallback fixture (CC0-1.0)."""
from pathlib import Path
import sys

root = Path(__file__).resolve().parents[5]
sys.path.insert(0, str(root / "crates/ref-text/tests/fixtures/emoji"))
from make_sbix import be, collection, font_tables

face = font_tables("MiRef COLRv1 Fixture", 4)
# Glyph 1 has no outline, glyph 2 has a base outline, and glyph 3 supplies the paint shape.
rectangle = be("5h2H", 1, 0, 0, 500, 600, 3, 0) + bytes([1] * 4)
rectangle += be("8h", 0, 500, 0, -500, 0, 0, 600, 0)
face[b"glyf"] = rectangle * 2
face[b"loca"] = be("5H", 0, 0, 0, len(rectangle) // 2, len(rectangle))
# Both base records reference the same PaintGlyph -> PaintSolid graph.
face[b"COLR"] = (be("HHIIH5I", 1, 0, 0, 0, 0, 34, 0, 0, 0, 0)
                 + be("IHIHI", 2, 1, 16, 2, 16)
                 + bytes([10, 0, 0, 6]) + be("HBHH", 3, 2, 0, 0x4000))
face[b"CPAL"] = be("4HIH", 0, 1, 1, 1, 14, 0) + bytes([0, 0, 255, 255])
dummy = font_tables("MiRef COLRv1 Dummy", 4)
(root / "web/tests/fixtures/text/emoji-colrv1.bin").write_bytes(collection([face, dummy]))
