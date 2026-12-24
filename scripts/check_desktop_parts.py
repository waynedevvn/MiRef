#!/usr/bin/env python3
"""Check binaries made by build_desktop_parts.sh before they are packaged and signed.

usage: check_desktop_parts.py DIR TARGET...   (env: MIREF_VERSION MIREF_BUILD MIREF_NOTICE_URL MIREF_RELEASE_PUBLIC_KEY_HEX,
and MIREF_PARTS_COMMIT, the commit they must come from)
"""
import hashlib
import json
import os
import pathlib
import sys

NEED = {
    "aarch64-apple-darwin": {"miref-gpui", "MiRefUpdater"},
    "x86_64-apple-darwin": {"miref-gpui", "MiRefUpdater"},
    "x86_64-pc-windows-msvc": {"miref-gpui.exe", "MiRefUpdater.exe", "miref_thumbs_win.dll"},
}


def main():
    root, targets = pathlib.Path(sys.argv[1]), sys.argv[2:]
    want = {"version": os.environ["MIREF_VERSION"], "build": os.environ["MIREF_BUILD"],
            "notice_url": os.environ["MIREF_NOTICE_URL"], "release_public_key": os.environ["MIREF_RELEASE_PUBLIC_KEY_HEX"],
            "commit": os.environ["MIREF_PARTS_COMMIT"]}
    for target in targets:
        folder = root / target
        info = json.loads((folder / "build.json").read_text())
        for key, value in {**want, "target": target}.items():
            if info.get(key) != value:
                sys.exit(f"{target}: {key} is not the one asked for")
        if set(info["files"]) != NEED[target]:
            sys.exit(f"{target}: unexpected file list")
        for name, digest in info["files"].items():
            if hashlib.sha256((folder / name).read_bytes()).hexdigest() != digest:
                sys.exit(f"{target}: {name} does not match build.json")
    print("parts ok: " + ", ".join(targets))


main()
