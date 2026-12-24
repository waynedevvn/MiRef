#!/usr/bin/env python3
"""Scan ref-core and gpui-native Rust sources for i18n keys and report missing/stale/mismatched entries."""
import json
import os
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SRC_DIRS = [
    ROOT / "crates/ref-core/src",
    ROOT / "spikes/gpui-native/src",
]
LOCALES_DIR = ROOT / "crates/ref-core/locales"
PLACEHOLDER_RE = re.compile(r"\{([A-Za-z0-9_]+)\}")


def skip_string(src: str, i: int) -> int:
    n = len(src)
    i += 1
    while i < n:
        if src[i] == "\\":
            i += 2
            continue
        if src[i] == "'":
            end = skip_char_literal(src, i)
            if end is not None:
                i = end
                continue
        if src[i] == '"':
            return i + 1
        i += 1
    return n


def skip_char_literal(src: str, i: int):
    n = len(src)
    if i + 1 >= n:
        return None
    if src[i + 1] == "\\":
        k = i + 2
        if k >= n:
            return None
        if src[k] == "u" and k + 1 < n and src[k + 1] == "{":
            end = src.find("}", k + 2)
            if end != -1 and end + 1 < n and src[end + 1] == "'":
                return end + 2
            return None
        if src[k] == "x" and k + 3 < n and src[k + 3] == "'":
            return k + 4
        if k + 1 < n and src[k + 1] == "'":
            return k + 2
        return None
    if i + 2 < n and src[i + 2] == "'" and src[i + 1] not in "\r\n":
        return i + 3
    return None


def skip_raw_string(src: str, i: int):
    n = len(src)
    j = i + 1
    hashes = 0
    while j < n and src[j] == "#":
        hashes += 1
        j += 1
    if j >= n or src[j] != '"':
        return None
    j += 1
    closing = '"' + "#" * hashes
    end = src.find(closing, j)
    return n if end == -1 else end + len(closing)


def parse_rust_string(src: str, start: int):
    n = len(src)
    i = start + 1
    out = []
    while i < n:
        ch = src[i]
        if ch == '"':
            return "".join(out), i + 1
        if ch == "\\":
            i += 1
            if i >= n:
                return None
            esc = src[i]
            if esc == "n":
                out.append("\n"); i += 1
            elif esc == "r":
                out.append("\r"); i += 1
            elif esc == "t":
                out.append("\t"); i += 1
            elif esc == "\\":
                out.append("\\"); i += 1
            elif esc == '"':
                out.append('"'); i += 1
            elif esc == "'":
                out.append("'"); i += 1
            elif esc == "0":
                out.append("\0"); i += 1
            elif esc in "\n\r":
                while i < n and src[i] in "\n\r \t":
                    i += 1
            elif esc == "u" and i + 1 < n and src[i + 1] == "{":
                end = src.find("}", i + 2)
                if end == -1:
                    return None
                out.append(chr(int(src[i + 2 : end], 16)))
                i = end + 1
            else:
                return None
        else:
            out.append(ch)
            i += 1
    return None


def parse_rust_raw_string(src: str, start: int):
    n = len(src)
    i = start + 1
    hashes = 0
    while i < n and src[i] == "#":
        hashes += 1
        i += 1
    if i >= n or src[i] != '"':
        return None
    i += 1
    closing = '"' + "#" * hashes
    end = src.find(closing, i)
    if end == -1:
        return None
    return src[i:end], end + len(closing)


def strip_test_modules(src: str) -> str:
    out = []
    n = len(src)
    i = 0
    marker = "#[cfg(test)]"
    while i < n:
        if src.startswith(marker, i):
            j = i + len(marker)
            k = j
            brace_pos = None
            while k < n:
                if src[k] == "{":
                    brace_pos = k
                    break
                if src[k] == ";":
                    break
                k += 1
            if brace_pos is not None and "mod " in src[j:brace_pos]:
                depth = 1
                p = brace_pos + 1
                while p < n and depth > 0:
                    if src[p] == '"':
                        p = skip_string(src, p); continue
                    if src[p] == "r" and p + 1 < n and src[p + 1] in '#"':
                        end = skip_raw_string(src, p)
                        if end is not None:
                            p = end; continue
                    if src[p] == "'":
                        end = skip_char_literal(src, p)
                        if end is not None:
                            p = end; continue
                    if src.startswith("//", p):
                        nl = src.find("\n", p)
                        p = n if nl == -1 else nl
                        continue
                    if src.startswith("/*", p):
                        p += 2
                        cdepth = 1
                        while p + 1 < n and cdepth > 0:
                            if src.startswith("/*", p):
                                cdepth += 1; p += 2
                            elif src.startswith("*/", p):
                                cdepth -= 1; p += 2
                            else:
                                p += 1
                        continue
                    if src[p] == "{":
                        depth += 1
                    elif src[p] == "}":
                        depth -= 1
                    p += 1
                i = p
                continue
        out.append(src[i])
        i += 1
    return "".join(out)


def scan_source_keys(src: str, out: set):
    src = strip_test_modules(src)
    n = len(src)
    i = 0
    while i < n:
        if src.startswith("//", i):
            nl = src.find("\n", i)
            i = n if nl == -1 else nl + 1
            continue
        if src.startswith("/*", i):
            i += 2
            depth = 1
            while i + 1 < n and depth > 0:
                if src.startswith("/*", i):
                    depth += 1; i += 2
                elif src.startswith("*/", i):
                    depth -= 1; i += 2
                else:
                    i += 1
            continue
        if src[i] == "'":
            end = skip_char_literal(src, i)
            if end is not None:
                i = end
                continue
        if src[i] == '"':
            i = skip_string(src, i)
            continue
        if src[i] == "r" and i + 1 < n and src[i + 1] in '#"':
            end = skip_raw_string(src, i)
            if end is not None:
                i = end
                continue
        if src[i].isascii() and (src[i].isalpha() or src[i] == "_"):
            start = i
            while i < n and src[i].isascii() and (src[i].isalnum() or src[i] == "_"):
                i += 1
            ident = src[start:i]
            if ident in ("tr", "trf", "tr_key"):
                prev = src[:start].rstrip()
                if prev.endswith("."):
                    continue
                j = i
                while j < n and src[j].isspace():
                    j += 1
                if j < n and src[j] == "(":
                    j += 1
                    while j < n and src[j].isspace():
                        j += 1
                    if j < n and src[j] == '"':
                        res = parse_rust_string(src, j)
                        if res is not None:
                            out.add(res[0])
                            i = res[1]
                            continue
                    elif j + 1 < n and src[j] == "r" and src[j + 1] in '#"':
                        res = parse_rust_raw_string(src, j)
                        if res is not None:
                            out.add(res[0])
                            i = res[1]
                            continue
            continue
        i += 1


def collect_source_keys() -> list[str]:
    keys = set()
    for base in SRC_DIRS:
        if not base.is_dir():
            continue
        for path in sorted(base.rglob("*.rs")):
            scan_source_keys(path.read_text(encoding="utf-8"), keys)
    return sorted(keys)


def main() -> int:
    source_keys = collect_source_keys()
    if "--dump" in sys.argv:
        idx = sys.argv.index("--dump")
        out_path = Path(sys.argv[idx + 1])
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(json.dumps(source_keys, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        print(f"Dumped {len(source_keys)} source keys to {out_path}")
        return 0

    source_set = set(source_keys)
    had_issues = False
    for catalog_path in sorted(LOCALES_DIR.glob("*.json")):
        data = json.loads(catalog_path.read_text(encoding="utf-8"))
        missing = [k for k in source_keys if k not in data]
        stale = [k for k in sorted(data) if k not in source_set]
        empty = [k for k, v in sorted(data.items()) if not v.strip()]
        bad_ph = [
            k
            for k, v in sorted(data.items())
            if set(PLACEHOLDER_RE.findall(k)) != set(PLACEHOLDER_RE.findall(v))
        ]
        print(
            f"{catalog_path.name}: {len(data)}/{len(source_keys)} keys "
            f"(missing={len(missing)}, stale={len(stale)}, empty={len(empty)}, bad_placeholders={len(bad_ph)})"
        )
        if missing or stale or empty or bad_ph:
            had_issues = True
            for k in missing:
                print(f"  MISSING: {k!r}")
            for k in stale:
                print(f"  STALE: {k!r}")
            for k in empty:
                print(f"  EMPTY: {k!r}")
            for k in bad_ph:
                print(f"  PLACEHOLDER: {k!r} -> {data[k]!r}")
    return 1 if had_issues else 0


if __name__ == "__main__":
    raise SystemExit(main())
