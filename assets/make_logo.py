"""Draws Hodie's logo files.

The icon is a calendar page whose squares follow the colors of the Church's year,
one square per week from Advent on. The wordmark is set in Marcellus SC
(by Astigmatic, SIL Open Font License), turned into outlines so no font is needed.

    pip install fonttools brotli
    python assets/make_logo.py path/to/MarcellusSC.ttf assets

Then, to remake the app icons in src-tauri/icons (needs rsvg-convert and ImageMagick):

    npx tauri icon assets/logo.svg                     # every size; delete the android/ios folders
    python assets/make_logo.py FONT /tmp/logo          # also writes logo-macos.svg (padded)
    npx tauri icon /tmp/logo/logo-macos.svg -o /tmp/mac && cp /tmp/mac/icon.icns src-tauri/icons/
    for s in 16 24 32; do rsvg-convert -w $s -h $s assets/logo-small.svg -o /tmp/s$s.png; done
    for s in 48 64 256; do rsvg-convert -w $s -h $s assets/logo.svg -o /tmp/f$s.png; done
    convert /tmp/s16.png /tmp/s24.png /tmp/s32.png /tmp/f48.png /tmp/f64.png /tmp/f256.png src-tauri/icons/icon.ico
    cp /tmp/s32.png src-tauri/icons/32x32.png && cp /tmp/s32.png src-tauri/icons/tray.png

The small sizes (16-32 px: tray, taskbar, title bar) use logo-small.svg, a simpler
drawing that stays readable when that small.
"""
import os, sys
from fontTools.ttLib import TTFont
from fontTools.pens.svgPathPen import SVGPathPen
from fontTools.pens.transformPen import TransformPen

NAVY = "#1F2A44"; CREAM = "#FBF7EE"; GOLD = "#C99A2E"; CRIMSON = "#9E2B2F"
VIOLET = "#5B3A86"; GREEN = "#2F6B3F"; ROSE = "#D58FA3"; TILE = "#EFE8DA"

# One square per week of the liturgical year, starting with Advent:
# Advent (Gaudete on the 3rd Sunday), Christmas, Ordinary Time, Lent (Laetare on the 4th Sunday),
# Easter, Pentecost, Ordinary Time.
SEASONS = ([VIOLET] * 2 + [ROSE] + [VIOLET] + [GOLD] * 2 + [GREEN] * 5 + [VIOLET] * 3 + [ROSE]
           + [VIOLET] * 2 + [GOLD] * 7 + [CRIMSON] + [GREEN] * 10)


def icon_body():
    s = [f'<rect width="256" height="256" rx="56" fill="{TILE}"/>',
         f'<rect x="40" y="48" width="176" height="172" rx="20" fill="{CREAM}" stroke="{NAVY}" stroke-width="6"/>',
         f'<path d="M40 82 V68 A20 20 0 0 1 60 48 H196 A20 20 0 0 1 216 68 V82 Z" fill="{NAVY}"/>']
    for x in (80, 164):
        s.append(f'<rect x="{x}" y="32" width="12" height="30" rx="6" fill="{GOLD}"/>')
    for k, c in enumerate(SEASONS):
        i, j = k % 7, k // 7
        s.append(f'<rect x="{52 + i * 22}" y="{94 + j * 23}" width="18" height="18" rx="4" fill="{c}"/>')
    return "\n  ".join(s)


def small_svg(size):
    """A simpler icon for 16-32 px (tray, small taskbar): the page fills the square and
    the year is shown in 12 bigger squares, in the same order."""
    cols = [VIOLET, ROSE, GOLD, GREEN, VIOLET, ROSE, GOLD, GOLD, CRIMSON, GREEN, GREEN, GREEN]
    s = [f'<rect x="14" y="30" width="228" height="214" rx="30" fill="{CREAM}" stroke="{NAVY}" stroke-width="16"/>',
         f'<path d="M14 92 V60 A30 30 0 0 1 44 30 H212 A30 30 0 0 1 242 60 V92 Z" fill="{NAVY}"/>']
    for x in (66, 172):
        s.append(f'<rect x="{x}" y="6" width="20" height="50" rx="10" fill="{GOLD}"/>')
    for k, c in enumerate(cols):
        i, j = k % 4, k // 4
        s.append(f'<rect x="{38 + i * 47}" y="{108 + j * 42}" width="39" height="34" rx="6" fill="{c}"/>')
    body = "\n  ".join(s)
    return (f'<svg xmlns="http://www.w3.org/2000/svg" width="{size}" height="{size}" viewBox="0 0 256 256">\n'
            f'  {body}\n</svg>\n')


def icon_svg(size=256, pad=0):
    """pad: fraction of the canvas left empty on each side (macOS icons use about 10%)."""
    scale = (1 - 2 * pad)
    off = 256 * pad
    return (f'<svg xmlns="http://www.w3.org/2000/svg" width="{size}" height="{size}" viewBox="0 0 256 256">\n'
            f'<g transform="translate({off:.2f} {off:.2f}) scale({scale:.4f})">\n  {icon_body()}\n</g>\n</svg>\n')


def text_path(font_file, text, cap_px):
    font = TTFont(font_file)
    upm = font["head"].unitsPerEm
    cap = getattr(font["OS/2"], "sCapHeight", 0) or 0.7 * upm
    k = cap_px / cap
    cmap = font.getBestCmap(); glyphs = font.getGlyphSet(); hmtx = font["hmtx"]
    pen = SVGPathPen(glyphs)
    x = 0
    for ch in text:
        g = cmap[ord(ch)]
        glyphs[g].draw(TransformPen(pen, (k, 0, 0, -k, x, 0)))
        x += hmtx[g][0] * k
    return pen.getCommands(), x


def wordmark_svg(font_file, text_color):
    cap = 120
    d, w = text_path(font_file, "Hodie", cap)
    tx, base = 256 + 48, 128 + cap / 2
    width = int(tx + w + 8)
    return (f'<svg xmlns="http://www.w3.org/2000/svg" width="{width // 2}" height="128" viewBox="0 0 {width} 256">\n'
            f'<title>Hodie</title>\n{icon_body()}\n'
            f'<path transform="translate({tx} {base:.1f})" fill="{text_color}" d="{d}"/>\n</svg>\n')


if __name__ == "__main__":
    font_file, out = sys.argv[1], sys.argv[2]
    os.makedirs(out, exist_ok=True)
    files = {
        "logo.svg": icon_svg(256),
        "logo-macos.svg": icon_svg(1024, pad=100 / 1024),
        "logo-small.svg": small_svg(32),
        "wordmark.svg": wordmark_svg(font_file, NAVY),
        "wordmark-dark.svg": wordmark_svg(font_file, CREAM),
    }
    for name, body in files.items():
        with open(os.path.join(out, name), "w") as f:
            f.write(body)
    print(sorted(files))
