# Desktop/exe icons from the logo: python3 tools/logo-icons.py logo/logo-schwarz-transparent.svg desktop/icons
# Black mark with a thin white outline on transparent (no filled inside), plus mono-black-*/mono-white-*
# (mark only) for the Windows taskbar icon that follows the theme (desktop/src/lib.rs). Afterwards copy the path into
# web/src/launcher/Frame.tsx (LOGO) and web/public/favicon.svg.
import re, sys
from PIL import Image, ImageDraw, ImageChops, ImageFilter
src, out = sys.argv[1], sys.argv[2]
d = re.search(r' d="([^"]+)"', open(src).read()).group(1)
tok = re.findall(r'[MCLZ]|-?\d+\.?\d*', d)
subs, cur, i, cmd = [], [], 0, None
def num():
    global i; v = float(tok[i]); i += 1; return v
while i < len(tok):
    if tok[i] in "MCLZ":
        cmd = tok[i]; i += 1
        if cmd == "Z":
            subs.append(cur); cur = []
        continue
    if cmd == "M":
        if cur: subs.append(cur)
        cur = [(num(), num())]; cmd = "L"
    elif cmd == "L":
        cur.append((num(), num()))
    elif cmd == "C":
        p0 = cur[-1]; p1 = (num(), num()); p2 = (num(), num()); p3 = (num(), num())
        for k in range(1, 25):
            t = k / 24; u = 1 - t
            cur.append(tuple(u**3*p0[j] + 3*u*u*t*p1[j] + 3*u*t*t*p2[j] + t**3*p3[j] for j in (0, 1)))
if cur: subs.append(cur)
xs = [p[0] for s in subs for p in s]; ys = [p[1] for s in subs for p in s]
cx, cy = (min(xs) + max(xs)) / 2, (min(ys) + max(ys)) / 2
ext = max(max(xs) - min(xs), max(ys) - min(ys))
def render(size):
    S = size * 8 if size <= 64 else size * 4
    ring = max(S * 0.035, S / size * 1.0)          # white outline width
    scale = (S - 2 * ring - 2) / ext
    mask = Image.new("L", (S, S), 0)
    for s in subs:
        m = Image.new("L", (S, S), 0)
        ImageDraw.Draw(m).polygon([((x - cx) * scale + S / 2, (y - cy) * scale + S / 2) for x, y in s], fill=255)
        mask = ImageChops.difference(mask, m)      # even-odd
    r = int(ring)
    grown = mask.filter(ImageFilter.GaussianBlur(r / 2)).point(lambda v: 255 if v > 12 else 0)
    im = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    im.paste((255, 255, 255, 255), mask=grown)
    im.paste((0, 0, 0, 255), mask=mask)
    return im.resize((size, size), Image.LANCZOS)
def mono(size, ink):
    """Mark only in one colour, no outline: the taskbar icon that follows the Windows theme."""
    S = size * 8 if size <= 64 else size * 4
    scale = (S - 2) / ext
    mask = Image.new("L", (S, S), 0)
    for s in subs:
        m = Image.new("L", (S, S), 0)
        ImageDraw.Draw(m).polygon([((x - cx) * scale + S / 2, (y - cy) * scale + S / 2) for x, y in s], fill=255)
        mask = ImageChops.difference(mask, m)
    im = Image.new("RGBA", (S, S), ink + (0,))
    im.putalpha(mask)
    return im.resize((size, size), Image.LANCZOS)
for ink, name in (((0, 0, 0), "black"), ((255, 255, 255), "white")):
    for size in (16, 24, 32, 48, 256):
        mono(size, ink).save(f"{out}/mono-{name}-{size}.png", optimize=True)
for name, size in (("32x32.png", 32), ("128x128.png", 128), ("256x256.png", 256), ("icon.png", 512)):
    render(size).save(f"{out}/{name}")
render(256).save(f"{out}/icon.ico", sizes=[(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)])
print(len(subs), cx, cy, ext)
