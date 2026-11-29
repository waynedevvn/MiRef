#!/usr/bin/env python3
"""Static checks for the dependency-free MiRef homepage."""

from html import unescape
from pathlib import Path
import re
import sys


ROOT = Path(__file__).resolve().parents[2]
WEBSITE = ROOT / "website"


def fail(message: str) -> None:
    print(f"FAIL: {message}", file=sys.stderr)
    raise SystemExit(1)


def visible_text(markup: str) -> str:
    """Visitor-facing text: tags, comments, scripts and styles removed."""
    markup = re.sub(r"<!--.*?-->", " ", markup, flags=re.S)
    markup = re.sub(r"<(script|style)\b[^>]*>.*?</\1\s*>", " ", markup, flags=re.S | re.I)
    return unescape(re.sub(r"<[^>]+>", " ", markup))


def main() -> None:
    required = ["index.html", "styles.css", "app.js", "theme-switch.js", "licence/index.html", "licence/licence.js", "licence/theme-init.js", "assets/miref-mark.svg", "assets/gallery-hyper-casual.svg"]
    for name in required:
        if not (WEBSITE / name).is_file():
            fail(f"missing {name}")
    html = (WEBSITE / "index.html").read_text(encoding="utf-8")
    css = (WEBSITE / "styles.css").read_text(encoding="utf-8")
    js = (WEBSITE / "app.js").read_text(encoding="utf-8")
    for tag in ("header", "main", "section", "footer"):
        if f"<{tag}" not in html:
            fail(f"missing semantic <{tag}>")
    for section in ("hero", "features", "together", "release", "licence"):
        if f'id="{section}"' not in html:
            fail(f"missing #{section} section")
    release_at = html.index('id="release"')
    licence_at = html.index('id="licence"')
    footer_at = html.index("<footer")
    if not release_at < licence_at < footer_at:
        fail("#licence must sit after #release and before the footer")
    nav = re.search(r'<nav aria-label="Primary navigation">(.*?)</nav>', html, re.S)
    if not nav or 'href="#licence">Licence</a>' not in nav.group(1):
        fail("primary navigation has no Licence link")
    if nav.group(1).index('href="#release"') > nav.group(1).index('href="#licence"'):
        fail("Licence nav link must come after Download")
    licence = html[licence_at:footer_at]
    licence_text = licence.lower()
    for text in (
        "free for personal and noncommercial use",
        "<h3>free</h3>",
        "no anticipated commercial application",
        "personal research",
        "study",
        "hobby projects",
        "charities",
        "schools and universities",
        "public research",
        "public safety",
        "health",
        "government",
        "regardless of funding",
        "commercial licence",
        "selling miref",
        "a paid service",
        "commercial research",
        "any other commercial use",
        "inside a company",
        "polyform noncommercial license 1.0.0",
        "based on miref by wayne",
    ):
        if text not in licence_text:
            fail(f"licence section is missing {text!r}")
    for name, needle in (
        ("full licence", 'href="https://github.com/waynedevvn/MiRef/blob/main/LICENSE"'),
        ("source code", 'href="https://github.com/waynedevvn/MiRef"'),
        ("commercial licence request", 'href="/licence"'),
    ):
        if needle not in licence:
            fail(f"licence section is missing the {name} link")
    if not re.search(r'class="button button-primary"[^>]*href="/licence"|href="/licence"[^>]*class="button button-primary"', licence):
        fail("commercial licence link must use the primary button style")
    if 'Commercial use needs a <a href="#licence">licence</a>' not in html:
        fail("download area lacks the licence note")
    if not re.search(r'<a[^>]+href="[^"]+windows[^>]*download', html, re.I):
        fail("Windows download link is not a download anchor")
    if 'aria-live="polite"' not in html:
        fail("release state is not aria-live")
    if 'class="release-panel"' in html or 'id="release-version"' in html:
        fail("duplicate release summary card is still present")
    if 'fetch("/update.json", { cache: "no-store" })' not in js:
        fail("manifest fetch must use cache: no-store")
    if "loadChangelog(manifest)" not in js:
        fail("release line is not driven by the signed manifest")
    for banned in ("pureref", "slot", "casino", "jackpot", "chrome", "safari", "photoshop"):
        if re.search(rf"\b{banned}\b", html + js, re.I):
            fail(f"homepage mentions {banned}")
    if "textContent" not in js or "innerHTML" in js:
        fail("manifest rendering must use textContent, not HTML injection")
    if "prefers-reduced-motion" not in css or "@media" not in css:
        fail("stylesheet lacks responsive/reduced-motion handling")
    if re.search(r"(?:src=|<link[^>]*href=)\"https?://", html, re.I) or "fonts.googleapis" in css.lower():
        fail("homepage includes a remote asset or font")
    if "min-width: 28px" not in css and "min-height: 28px" not in css:
        fail("controls do not declare the 28px minimum")

    footer = html[footer_at:]
    if "Source on GitHub, free for personal and noncommercial use" not in footer:
        fail("homepage footer lacks the source/licence summary link")
    if not re.search(r'<a[^>]*href="https://github\.com/waynedevvn/MiRef"[^>]*>Source on GitHub', footer):
        fail("homepage footer source link is not the repo")
    if not re.search(r'<a[^>]*href="/licence"[^>]*>Commercial licence</a>', footer):
        fail("homepage footer lacks the commercial licence link")

    home_text = visible_text(html).lower()
    for claim in ("apache", "open source"):
        if claim in home_text:
            fail(f"homepage still claims {claim}")
    if re.search(r"\bmit\b", home_text):
        fail("homepage still claims MIT")

    licence_html = (WEBSITE / "licence/index.html").read_text(encoding="utf-8")
    licence_js = (WEBSITE / "licence/licence.js").read_text(encoding="utf-8")
    theme_init = (WEBSITE / "licence/theme-init.js").read_text(encoding="utf-8")
    theme_switch = (WEBSITE / "theme-switch.js").read_text(encoding="utf-8")
    for tag in ("header", "main", "section", "footer", "form"):
        if f"<{tag}" not in licence_html:
            fail(f"licence page is missing semantic <{tag}>")
    if 'class="licence-page"' not in licence_html:
        fail("licence page lacks the licence-page body hook")
    if not re.search(r'<link rel="stylesheet" href="/styles\.css(?:\?[^"]*)?">', licence_html):
        fail("licence page does not load the shared stylesheet")
    if "miref:site-theme" not in theme_init or 'data-theme-switch' not in licence_html:
        fail("licence page lacks the light/dark theme switch")
    for text in (
        "free for personal use",
        "no anticipated commercial application",
        "personal research",
        "study",
        "hobby projects",
        "charities",
        "schools and universities",
        "public research",
        "public safety",
        "health",
        "government",
        "regardless of funding",
        "selling miref",
        "a paid service",
        "commercial research",
        "any other commercial use",
        "inside a company",
        "polyform noncommercial license 1.0.0",
        "based on miref by wayne",
    ):
        if text not in licence_html.lower():
            fail(f"licence page is missing {text!r}")
    for name, needle in (
        ("full licence", 'href="https://github.com/waynedevvn/MiRef/blob/main/LICENSE"'),
        ("trademarks", 'href="https://github.com/waynedevvn/MiRef/blob/main/TRADEMARKS.md"'),
    ):
        if needle not in licence_html:
            fail(f"licence page is missing the {name} link")
    if 'action="/api/licence"' not in licence_html or 'method="post"' not in licence_html:
        fail("licence form does not post to /api/licence")
    if re.search(r"<select\b", licence_html, re.I):
        fail("licence form must not use a native select")
    for field, attr in (
        ("name", 'name="name"'),
        ("email", 'name="email"'),
        ("company", 'name="company"'),
        ("country", 'name="country"'),
        ("use", 'name="use"'),
    ):
        if attr not in licence_html:
            fail(f"licence form lacks the {field} field")
    for limit in ('maxlength="200"', 'maxlength="254"', 'maxlength="4000"'):
        if limit not in licence_html:
            fail(f"licence form is missing {limit}")
    if not re.search(r'<textarea[^>]*name="use"[^>]*required', licence_html):
        fail("intended use is not a required textarea")
    if 'type="email"' not in licence_html:
        fail("email field is not type=email")
    team_values = re.findall(r'name="team_size" value="([^"]+)"', licence_html)
    if team_values != ["1", "2–10", "11–50", "51–200", "200+"]:
        fail(f"team size options are wrong: {team_values}")
    if not re.search(r'<div class="honeypot" aria-hidden="true">.*?name="website".*?tabindex="-1"', licence_html, re.S):
        fail("licence form lacks the hidden honeypot")
    if 'name="website" type="hidden"' in licence_html:
        fail("honeypot must not be a hidden input")
    if 'aria-live="polite"' not in licence_html:
        fail("licence form status is not aria-live")
    if "alert(" in licence_html or "alert(" in licence_js:
        fail("licence page must not use alert()")
    if not re.search(r'<p class="field-error" id="licence-name-error" hidden>', licence_html):
        fail("licence name field has no inline error slot")
    if 'id="licence-submit"' not in licence_html:
        fail("licence form has no submit button")
    if 'fetch(form.action' not in licence_js or 'form.addEventListener("submit"' not in licence_js:
        fail("licence.js does not submit the form to the API")
    scripts = re.findall(r'<script[^>]*\bsrc="([^"]+)"', licence_html)
    expected_scripts = [
        r"/licence/theme-init\.js(?:\?[^\"']*)?",
        r"/theme-switch\.js(?:\?[^\"']*)?",
        r"/licence/licence\.js(?:\?[^\"']*)?",
    ]
    if len(scripts) != len(expected_scripts) or any(
        not re.fullmatch(pattern, src) for pattern, src in zip(expected_scripts, scripts)
    ):
        fail(f"licence page loads unexpected scripts: {scripts}")
    inline_scripts = re.findall(r"<script(?![^>]*\bsrc=)[^>]*>(.*?)</script\s*>", licence_html, re.S | re.I)
    if any(body.strip() for body in inline_scripts):
        fail("licence page has an inline script body")
    if licence_html.index("theme-init.js") > licence_html.index("/styles.css"):
        fail("theme initialisation must load before the stylesheet")
    if re.search(r"<form[^>]*\bnovalidate\b", licence_html, re.I):
        fail("licence form markup must keep native validation")
    if "form.noValidate = true" not in licence_js:
        fail("licence.js must disable native validation after it takes over")
    if "Apache 2.0" in licence_html:
        fail("licence page still mentions Apache 2.0")
    if "Source on GitHub, free for personal and noncommercial use" not in licence_html or 'href="/licence">Commercial licence</a>' not in licence_html:
        fail("licence page footer lacks the source and commercial licence links")
    remote = r'(?:src=|<link(?![^>]*rel="canonical")[^>]*href=)"https?://'
    if re.search(remote, licence_html, re.I) or "fonts.googleapis" in css.lower():
        fail("licence page includes a remote asset or font")

    for page, markup in (("homepage", html), ("licence page", licence_html)):
        for needle in (
            'class="theme-switch"',
            'role="radiogroup"',
            'class="theme-switch__thumb"',
            'class="theme-switch__option"',
            "data-theme-switch",
        ):
            if needle not in markup:
                fail(f"{page} theme switch is missing {needle!r}")
        if "/theme-switch.js" not in markup:
            fail(f"{page} does not load the shared theme-switch.js")
    if html.index("/theme-switch.js") > html.index("/app.js"):
        fail("theme-switch.js must load before app.js")
    home_switch = re.search(r'<div class="theme-switch".*?</div>', html, re.S)
    licence_switch = re.search(r'<div class="theme-switch".*?</div>', licence_html, re.S)
    if not home_switch or not licence_switch or home_switch.group(0) != licence_switch.group(0):
        fail("the homepage and licence page must use the same theme switch markup")
    for needle in ("aria-checked", "ArrowRight", "ArrowLeft", "Home", "End"):
        if needle not in theme_switch:
            fail(f"theme-switch.js does not handle {needle!r}")
    for needle in (".theme-switch__thumb", ".theme-switch__option", "prefers-reduced-motion", "forced-colors"):
        if needle not in css:
            fail(f"styles.css lacks {needle!r} for the theme switch")
    for name, source in (("app.js", js), ("licence.js", licence_js)):
        if ".theme-switch__option" in source or "[data-theme-switch]" in source:
            fail(f"{name} duplicates the theme switch; it belongs in theme-switch.js")

    # The homepage is MiRef's own work: no borrowed component names, tokens or
    # attribution links. The needles are split so this checker does not match
    # its own source, and the scan covers the whole website tree.
    banned = ("luci" + "an", "u" + "039", "--" + "ux-", 'class="' + "ux")
    for path in sorted(WEBSITE.rglob("*")):
        if not path.is_file() or "__pycache__" in path.parts:
            continue
        text = path.read_text(encoding="utf-8", errors="ignore").lower()
        for needle in banned:
            if needle in text:
                fail(f"{path.relative_to(ROOT)} still contains {needle!r}")

    print("PASS: homepage and licence page structure, footer links, local assets, manifest handling, shared theme switch, and responsive CSS checks")


if __name__ == "__main__":
    main()
