#!/usr/bin/env python3
"""Generates report-test-font.ttf: a tiny TrueType font for the PDF report tests (ADR 0068).

Every glyph is a plain rectangle; the font only exists so that the tests do not depend on the
fonts installed on the machine. It covers ASCII, Cyrillic, Greek, Arabic, Devanagari, a handful
of CJK ideographs and Hangul syllables, and a few typographic signs. Part of FLOW, same licence
(AGPL-3.0-or-later); contains no third-party outlines.

Also generates report-test-font-cjk-ja.ttf and report-test-font-cjk-ko.ttf: a few Han characters
only, named like the Japanese and Korean system fonts ("Yu Gothic", "Malgun Gothic"), so the
tests can check that the report language picks the CJK font. Same rectangle glyphs, no outlines
of the real fonts.

Run: python3 make_report_test_font.py   (needs fontTools)
"""
import os

from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen

CHARS = (
    [chr(c) for c in range(0x20, 0x7F)]
    + [chr(c) for c in range(0x0410, 0x0450)]  # Cyrillic А–я
    + [chr(c) for c in range(0x0391, 0x03CA)]  # Greek
    + [chr(c) for c in range(0x0621, 0x064B)]  # Arabic letters
    + [chr(c) for c in range(0x0900, 0x0970)]  # Devanagari
    + list("你好世界报告案件日本語안녕하세요–—·…“”‘’€")
)


def rect(width, height):
    pen = TTGlyphPen(None)
    pen.moveTo((50, 0))
    pen.lineTo((50, height))
    pen.lineTo((width - 50, height))
    pen.lineTo((width - 50, 0))
    pen.closePath()
    return pen.glyph()


def build(chars, family, ps_name, filename):
    names = [".notdef"] + [f"u{ord(c):04X}" for c in chars]
    fb = FontBuilder(1000, isTTF=True)
    fb.setupGlyphOrder(names)
    fb.setupCharacterMap({ord(c): f"u{ord(c):04X}" for c in chars})
    glyphs = {".notdef": rect(500, 700)}
    metrics = {".notdef": (500, 50)}
    for c in chars:
        n = f"u{ord(c):04X}"
        if c == " ":
            glyphs[n] = TTGlyphPen(None).glyph()
            metrics[n] = (250, 0)
            continue
        wide = ord(c) >= 0x3000
        w = 1000 if wide else 550
        glyphs[n] = rect(w, 700)
        metrics[n] = (w, 50)
    fb.setupGlyf(glyphs)
    fb.setupHorizontalMetrics(metrics)
    fb.setupHorizontalHeader(ascent=900, descent=-200)
    fb.setupNameTable({"familyName": family, "styleName": "Regular", "psName": ps_name})
    fb.setupOS2(sTypoAscender=900, sTypoDescender=-200, usWinAscent=900, usWinDescent=200)
    fb.setupPost()
    fb.save(os.path.join(os.path.dirname(os.path.abspath(__file__)), filename))


def main():
    build(CHARS, "FLOW Report Test", "FLOWReportTest-Regular", "report-test-font.ttf")
    han = list("你好世界报告案件日本語")
    build(han, "Yu Gothic", "FLOWTestYuGothic-Regular", "report-test-font-cjk-ja.ttf")
    build(han, "Malgun Gothic", "FLOWTestMalgunGothic-Regular", "report-test-font-cjk-ko.ttf")


if __name__ == "__main__":
    main()
