#!/usr/bin/env python3
"""Draw the README language buttons and write the language bar into every README.

Run from anywhere: scripts/lang-bar.py. To add a language, add it to LANGS and create
readme/README.<tag>.md with the two `languages:` markers.
"""
import pathlib
import re

ROOT = pathlib.Path(__file__).resolve().parent.parent
IMAGES = "docs/images/readme"
# Tag, name, and the width of the name in px at font size 13.
LANGS = [
    ("en", "English", 45), ("vi", "Tiếng Việt", 61), ("zh-CN", "简体中文", 52),
    ("zh-TW", "繁體中文", 52), ("ja", "日本語", 39), ("ko", "한국어", 37), ("es", "Español", 48),
    ("pt-BR", "Português (Brasil)", 108), ("fr", "Français", 51), ("de", "Deutsch", 50),
    ("ru", "Русский", 51), ("uk", "Українська", 71), ("tr", "Türkçe", 42), ("ar", "العربية", 40),
]
ROW = 7
FONT = "system-ui,-apple-system,'Segoe UI','Noto Sans','Noto Sans CJK SC',sans-serif"
# Fill, border and text colour.
STYLES = {
    "active": ("#b4532f", "#b4532f", "#ffffff"),
    "light": ("#f6f8fa", "#d1d9e0", "#424a53"),
    "dark": ("#161b22", "#30363d", "#c9d1d9"),
}


def pill(label, text_width, style, height=30, size=13, weight=500):
    fill, border, text = STYLES[style]
    w = text_width + 26
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{height}" viewBox="0 0 {w} {height}" role="img" aria-label="{label}">'
        f'<rect x=".5" y=".5" width="{w - 1}" height="{height - 1}" rx="{(height - 1) / 2}" fill="{fill}" stroke="{border}"/>'
        f'<text x="{w / 2}" y="{height / 2 + size * 0.35:.1f}" text-anchor="middle" font-family="{FONT}" font-size="{size}" font-weight="{weight}" fill="{text}">{label}</text></svg>\n'
    )


def bar(current):
    up = "" if current == "en" else "../"
    lines = []
    for i, (tag, name, _) in enumerate(LANGS):
        if i and i % ROW == 0:
            lines.append("<br>")
        src = f"{up}{IMAGES}/lang-{tag}"
        if tag == current:
            lines.append(f'<a href="#manta"><img src="{src}-active.svg" alt="{name}" height="30"></a>')
            continue
        href = f"{up}README.md" if tag == "en" else f"{'' if up else 'readme/'}README.{tag}.md"
        lines.append(
            f'<a href="{href}"><picture><source media="(prefers-color-scheme: dark)" srcset="{src}-dark.svg">'
            f'<img src="{src}-light.svg" alt="{name}" height="30"></picture></a>'
        )
    return "\n".join(f"  {line}" for line in lines)


out = ROOT / IMAGES
out.mkdir(parents=True, exist_ok=True)
for tag, name, width in LANGS:
    for style in STYLES:
        (out / f"lang-{tag}-{style}.svg").write_text(pill(name, width, style), encoding="utf-8")
(out / "website.svg").write_text(pill("mantadb.dev →", 130, "active", 40, 15, 600), encoding="utf-8")

for tag, _, _ in LANGS:
    readme = ROOT / ("README.md" if tag == "en" else f"readme/README.{tag}.md")
    text, found = re.subn(
        r"(<!-- languages:start[^\n]*-->\n).*?(<!-- languages:end -->)",
        lambda m: f'{m[1]}<p align="center">\n{bar(tag)}\n</p>\n{m[2]}',
        readme.read_text(encoding="utf-8"),
        flags=re.S,
    )
    assert found == 1, f"{readme} needs one pair of languages markers"
    readme.write_text(text, encoding="utf-8")
