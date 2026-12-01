"""Build the small WOFF2 faces the marketing site ships.

SA Hazm carries Arabic letters plus punctuation, but no Latin letters and no
Latin digits: one compact face per Arabic weight is enough. Inter-Latin (SIL
OFL 1.1) supplies the Latin letters that SA Hazm does not have, so the wordmark
and English copy no longer depend on whatever system font the visitor has.
globals.css keeps a precise unicode-range for each face.

Run from OraxDesk_WEB with: python subset_fonts.py
"""

from fontTools import subset
from fontTools.ttLib import TTFont
import os

fonts = [
    "SAHazm-Regular.ttf",
    "SAHazm-Medium.ttf",
    "SAHazm-SemiBold.ttf",
    "SAHazm-Bold.ttf",
    # Latin companion (SIL OFL 1.1, see OFL-Inter.txt). Variable file: one
    # WOFF2 covers every weight, unlike the four Arabic faces above.
    "Inter-Latin.ttf",
]
src_dir = "fonts-src"
dst_dir = "public/fonts"
os.makedirs(dst_dir, exist_ok=True)

# Arabic blocks, general punctuation and basic Latin (the last two only carry
# punctuation in this typeface; the letters fall back to the system stack).
unicode_ranges = [
    (0x0020, 0x007E),
    (0x00A0, 0x00FF),
    (0x0600, 0x06FF),
    (0x0750, 0x077F),
    (0x08A0, 0x08FF),
    (0xFB50, 0xFDFF),
    (0xFE70, 0xFEFF),
    (0x2000, 0x206F),
]
cps = set()
for lo, hi in unicode_ranges:
    cps.update(range(lo, hi + 1))

for fname in fonts:
    src = os.path.join(src_dir, fname)
    if not os.path.exists(src):
        # Fail loudly: a partial rebuild would otherwise leave a stale face
        # behind while the build still reported success.
        raise FileNotFoundError(f"Missing source font: {src}")
    base = fname.replace(".ttf", "")
    out = os.path.join(dst_dir, f"{base}.woff2")
    font = TTFont(src)
    opts = subset.Options()
    opts.with_zopfli = False
    sub = subset.Subsetter(options=opts)
    sub.populate(unicodes=cps)
    sub.subset(font)
    # Options.flavor is only honoured by the CLI's `main()`. Set it on the
    # font itself or fontTools writes plain TrueType into a .woff2 file.
    font.flavor = "woff2"
    font.save(out)
    print(f"{base}.woff2: {os.path.getsize(out)/1024:.1f} KB "
          f"(source {os.path.getsize(src)/1024:.1f} KB)")
