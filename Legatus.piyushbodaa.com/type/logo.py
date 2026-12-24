"""
Draws the Legatus wordmark and icon from the display face.

The T is a vexillum, the flag a Roman commander's orders were given under: its bar is the crossbar,
its stem is the pole, and a red flag hangs between them.

    python logo.py ../src/fonts/legatus-rustica.woff2 ../src/assets/wordmark.svg ../public/favicon.svg
"""
import sys

from fontTools.pens.svgPathPen import SVGPathPen
from fontTools.pens.transformPen import TransformPen
from fontTools.ttLib import TTFont

font_path, wordmark_path, icon_path = sys.argv[1:]
font = TTFont(font_path)
glyphs, cmap, widths = font.getGlyphSet(), font.getBestCmap(), font['hmtx']
CAP = 700


def kerning(left, right):
    for lookup in font['GPOS'].table.LookupList.Lookup:
        for sub in lookup.SubTable:
            sub = getattr(sub, 'ExtSubTable', sub)
            if left in getattr(sub.Coverage, 'glyphs', []):
                for pair in sub.PairSet[sub.Coverage.glyphs.index(left)].PairValueRecord if sub.Format == 1 else []:
                    if pair.SecondGlyph == right:
                        return pair.Value1.XAdvance
    return 0


def outline(glyph, x):
    pen = SVGPathPen(glyphs, ntos=lambda v: f'{v:g}')
    glyphs[glyph].draw(TransformPen(pen, (1, 0, 0, -1, x, CAP)))
    return pen.getCommands()


names = [cmap[ord(c)] for c in 'LEGATUS']
x, paths, flag = -font['glyf'][names[0]].xMin, [], None
for i, name in enumerate(names):
    paths.append(outline(name, x))
    if name == 'T':
        g = font['glyf'][name]
        flag = (x + g.xMin + 24, x + g.xMax - 24)
    x += widths[name][0] + (kerning(name, names[i + 1]) if i + 1 < len(names) else 0)
right = x - widths['S'][0] + font['glyf']['S'].xMax

BAR = 128  # depth of the T's bar, just inside its lower edge
f0, f1 = (round(v) for v in flag)
open(wordmark_path, 'w').write(
    f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 -10 {right:.0f} 720" role="img" aria-label="Legatus">'
    f'<path fill="currentColor" d="{"".join(paths)}"/>'
    f'<path class="flag" fill="#b8270f" d="M{f0} {BAR}H{f1}V{BAR + 318}H{f0}z"/></svg>\n')

# The icon is the standard alone, redrawn on a 32 unit grid so it stays sharp at 16 pixels.
open(icon_path, 'w').write(
    '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">'
    '<rect width="32" height="32" rx="5" fill="#e9e2d0"/>'
    '<path fill="#15191b" d="M16 1l3 4-2 2v24h-2V7l-2-2z"/>'
    '<path fill="#b8270f" d="M6 10h20v14h-2v-2h-2v2h-2v-2h-2v2h-4v-2h-2v2h-2v-2H8v2H6z"/>'
    '<path fill="#15191b" d="M4 7h24v3H4z"/></svg>\n')
