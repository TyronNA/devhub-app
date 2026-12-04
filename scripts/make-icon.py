#!/usr/bin/env python3
"""Vẽ AppIcon.icns từ glyph 4 ô của devhub.svg (viewBox 24: ô 6×6 trên, 6×8 dưới).
Không có rasterizer SVG trên máy nên vẽ thẳng bằng Pillow; kết quả commit vào assets/ —
build .app không cần Pillow. Chạy: python3 scripts/make-icon.py"""
import os, subprocess, sys, tempfile
from PIL import Image, ImageDraw, ImageFilter

S = 1024
def render(size=S):
    k = 4  # supersample để viền mượt
    n = size * k
    img = Image.new("RGBA", (n, n), (0, 0, 0, 0))
    # Lưới icon macOS: thân 824/1024, bo góc ~185/824.
    m, body = n * 100 // 1024, n * 824 // 1024
    r = body * 185 // 824
    shadow = Image.new("RGBA", (n, n), (0, 0, 0, 0))
    ImageDraw.Draw(shadow).rounded_rectangle((m, m + n // 64, m + body, m + body + n // 64), r, fill=(0, 0, 0, 110))
    img.alpha_composite(shadow.filter(ImageFilter.GaussianBlur(n // 90)))
    bg = Image.new("RGBA", (n, n))
    top, bot = (44, 46, 58), (20, 21, 28)
    d = ImageDraw.Draw(bg)
    for y in range(n):
        t = min(max((y - m) / body, 0), 1)
        d.line([(0, y), (n, y)], fill=tuple(int(a + (b - a) * t) for a, b in zip(top, bot)) + (255,))
    mask = Image.new("L", (n, n), 0)
    ImageDraw.Draw(mask).rounded_rectangle((m, m, m + body, m + body), r, fill=255)
    img.paste(bg, (0, 0), mask)
    # Glyph: bbox x 5..19, y 4..20 trong viewBox 24 → căn giữa thân icon.
    unit = body * 0.58 / 16
    ox = m + body / 2 - 7 * unit
    oy = m + body / 2 - 8 * unit
    tiles = [((5, 4, 6, 6), (217, 119, 87)), ((13, 4, 6, 6), (236, 236, 240)),
             ((5, 12, 6, 8), (236, 236, 240)), ((13, 12, 6, 8), (120, 200, 190))]
    g = ImageDraw.Draw(img)
    for (x, y, w, h), col in tiles:
        x0, y0 = ox + (x - 5) * unit, oy + (y - 4) * unit
        g.rounded_rectangle((x0, y0, x0 + w * unit, y0 + h * unit), unit * 0.9, fill=col + (255,))
    return img.resize((size, size), Image.LANCZOS)

def main():
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    big = render()
    big.save(os.path.join(root, "assets", "icon-1024.png"))
    with tempfile.TemporaryDirectory() as t:
        iset = os.path.join(t, "AppIcon.iconset"); os.mkdir(iset)
        for s in (16, 32, 128, 256, 512):
            big.resize((s, s), Image.LANCZOS).save(os.path.join(iset, f"icon_{s}x{s}.png"))
            big.resize((s * 2, s * 2), Image.LANCZOS).save(os.path.join(iset, f"icon_{s}x{s}@2x.png"))
        subprocess.run(["iconutil", "-c", "icns", iset, "-o", os.path.join(root, "assets", "AppIcon.icns")], check=True)
    print("OK", os.path.getsize(os.path.join(root, "assets", "AppIcon.icns")), "bytes")

if __name__ == "__main__":
    sys.exit(main())
