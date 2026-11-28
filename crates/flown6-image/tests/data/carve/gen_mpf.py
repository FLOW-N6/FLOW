"""Creates mpf.jpg: main image 96 x 64 and a follow-up image 48 x 32 with MPF index (Pillow, format MPO).
Pillow 10.2 writes the length of the MPF segment correctly only for exactly two images."""
import sys
from PIL import Image, ImageDraw


def img(w, h, seed=0):
    im = Image.new("RGB", (w, h), (30 + seed * 40, 90, 160))
    d = ImageDraw.Draw(im)
    for i in range(0, w, 16):
        d.line((i, 0, w - i, h), fill=(255 - i % 200, i % 255, 80), width=3)
    d.ellipse((w // 4, h // 4, 3 * w // 4, 3 * h // 4), outline=(255, 255, 0), width=4)
    return im


img(96, 64).save(sys.argv[1], format="MPO", save_all=True, append_images=[img(48, 32, seed=2)], quality=60)
