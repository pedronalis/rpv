# /// script
# requires-python = ">=3.10"
# dependencies = ["fonttools==4.61.1"]
# ///
"""Generate synthetic metrics fixtures without importing any third-party glyphs."""
from pathlib import Path
from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen


def build(name, filename, codepoint, span):
    font = FontBuilder(1000, isTTF=True)
    font.setupGlyphOrder([".notdef", "space", "M"])
    font.setupCharacterMap({32: "space", codepoint: "M"})
    glyphs = {}
    for glyph in [".notdef", "space", "M"]:
        pen = TTGlyphPen(None)
        if glyph == "M":
            pen.moveTo((0, 0))
            for point in [(0, 700), (200, 700), (400, 300), (600, 700),
                          (800, 700), (800, 0), (600, 0), (600, 350),
                          (400, 0), (200, 350), (200, 0)]:
                pen.lineTo(point)
            pen.closePath()
        glyphs[glyph] = pen.glyph()
    font.setupGlyf(glyphs)
    font.setupHorizontalMetrics({".notdef": (1000, 0), "space": (500, 0), "M": (1000, 0)})
    font.setupHorizontalHeader(ascent=800, descent=-200)
    postscript = name.replace(" ", "") + "-Regular"
    font.setupNameTable({"familyName": name, "styleName": "Regular",
                         "uniqueFontIdentifier": postscript + "-1", "fullName": name + " Regular",
                         "psName": postscript, "version": "Version 1.0"})
    font.setupOS2(sTypoAscender=800, sTypoDescender=-200,
                  usWinAscent=1000, usWinDescent=span - 1000)
    font.setupPost()
    font.setupMaxp()
    font.setupHead(created=2082844800, modified=2082844800)
    font.font.recalcTimestamp = False
    font.save(Path(__file__).parent / filename)


if __name__ == "__main__":
    build("RPV CSS Metrics", "css-metrics.ttf", 77, 1250)
    build("RPV CSS Fallback", "css-fallback.ttf", 0x10FFFD, 1500)
