#!/usr/bin/env python3
"""Check homepage assets and prevent the retired reference image returning."""
from pathlib import Path
import xml.etree.ElementTree as ET

WEBSITE = Path(__file__).resolve().parents[1]


def main() -> None:
    assert not (WEBSITE / "assets/board-preview.webp").exists(), "Retired image must not be published"
    assert "board-preview.webp" not in (WEBSITE / "index.html").read_text(), "Retired image is still referenced"
    for name in ("miref-mark", "miref-wordmark", "gallery-hyper-casual", "gallery-web", "gallery-visual-system"):
        path = WEBSITE / "assets" / f"{name}.svg"
        root = ET.parse(path).getroot()
        assert root.tag.endswith("svg"), f"Invalid SVG: {name}"
        assert "viewBox" in root.attrib, f"Missing scalable dimensions: {name}"
    print("PASS: original vector assets valid; retired reference image absent")


if __name__ == "__main__":
    main()
