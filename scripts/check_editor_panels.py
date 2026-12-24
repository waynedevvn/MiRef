#!/usr/bin/env python3
"""Check that the copies of the editor panel list agree.

crates/miref-web/src/lib.rs `EDITOR_PANELS` is the truth the shell uses; crates/ref-core/tests/it/web_editor_panels.rs keeps
a full copy for its tests; web/src/app/edit.ts `EDITOR_ONLY` is the part only an editor gets *and that is on screen without a user action*
(editor minus viewer minus the panels that exist only while open, listed in OPEN_ONLY below). A new editor panel
fails this check until it is put on one side.
"""
import re
import sys

# Editor-only panels that the core returns only while a menu or dialog is open: no sign of "this is an editor".
OPEN_ONLY = {"mainMenu", "settings", "importMedia", "importProgress", "importChoice",
             "manageImages", "exportImages", "helpOverlay"}

def read(path):
    with open(path, encoding="utf-8") as f:
        return f.read()

names = dict(re.findall(r'\(Panel::(\w+), "(\w+)"\)', read("crates/ref-core/src/ui.rs")))

def panels(src, const):
    m = re.search(r"const %s: \[Panel; \d+\] = \[(.*?)\];" % const, src, re.S)
    if not m:
        sys.exit("check_editor_panels: const %s not found" % const)
    out = re.findall(r"Panel::(\w+)", m.group(1))
    missing = [p for p in out if p not in names]
    if missing:
        sys.exit("check_editor_panels: no stable name for %s" % missing)
    return {names[p] for p in out}

web = read("crates/miref-web/src/lib.rs")
editor, viewer = panels(web, "EDITOR_PANELS"), panels(web, "VIEWER_PANELS")
core_copy = panels(read("crates/ref-core/tests/it/web_editor_panels.rs"), "EDITOR_PANELS")
ts = read("web/src/app/edit.ts")
m = re.search(r"EDITOR_ONLY = new Set\(\[(.*?)\]\)", ts, re.S)
if not m:
    sys.exit("check_editor_panels: EDITOR_ONLY not found in web/src/app/edit.ts")
ts_only = set(re.findall(r"'(\w+)'", m.group(1)))

bad = False
if editor != core_copy:
    print("EDITOR_PANELS differs: miref-web only %s, ref-core test only %s" % (sorted(editor - core_copy), sorted(core_copy - editor)))
    bad = True
expected = editor - viewer - OPEN_ONLY
if expected != ts_only:
    print("EDITOR_ONLY in web/src/app/edit.ts should be EDITOR_PANELS minus VIEWER_PANELS minus OPEN_ONLY: missing %s, extra %s"
          % (sorted(expected - ts_only), sorted(ts_only - expected)))
    bad = True
if bad:
    sys.exit(1)
print("ok: editor panels agree (%d editor, %d editor-only)" % (len(editor), len(ts_only)))
