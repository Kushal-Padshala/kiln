"""Turns the kiln from kiln's entrance animation into the README logo.

    KILN_LOGO=/tmp/kl cargo test --release logo -- --ignored
    python3 assets/logo.py /tmp/kl          # needs Pillow

Writes assets/kiln-dark.png (the night kiln) and assets/kiln-light.png (by day).
"""
import struct, sys
from pathlib import Path
from PIL import Image, ImageDraw, ImageFilter

src = Path(sys.argv[1])
out = Path(__file__).resolve().parent
WIDTH = 420  # final width in pixels; rendered larger and scaled down

for name, file in [("night", "kiln-dark.png"), ("day", "kiln-light.png")]:
    raw = (src / f"{name}.rgba").read_bytes()
    w, h = struct.unpack("<II", raw[:8])
    img = Image.frombytes("RGBA", (w, h), raw[8:])
    # Embers off the chimney: soft glowing dots.
    glow = Image.new("RGBA", (w, h), (0, 0, 0, 0))
    dots = Image.new("RGBA", (w, h), (0, 0, 0, 0))
    gd, dd = ImageDraw.Draw(glow), ImageDraw.Draw(dots)
    for line in (src / f"{name}.sparks").read_text().split("\n"):
        if not line.strip():
            continue
        x, y, r, g, b, a = map(float, line.split())
        if name == "day":  # pale embers vanish on white: warm them
            r, g, b = r * 0.5 + 0.47, g * 0.5 + 0.22, b * 0.5 + 0.05
        c = (int(min(r, 1) * 255), int(min(g, 1) * 255), int(min(b, 1) * 255))
        k = int(255 * min(a, 1.0))
        gd.ellipse([x - 9, y - 9, x + 9, y + 9], fill=c + (k // 3,))
        dd.ellipse([x - 3, y - 3, x + 3, y + 3], fill=c + (k,))
    img = Image.alpha_composite(img, glow.filter(ImageFilter.GaussianBlur(6)))
    img = Image.alpha_composite(img, dots)
    # Trim to what was drawn, with a little air.
    box = img.getchannel("A").point(lambda v: 255 if v > 6 else 0).getbbox()
    pad = 24
    img = img.crop((max(box[0] - pad, 0), max(box[1] - pad, 0), min(box[2] + pad, w), min(box[3] + pad, h)))
    img = img.resize((WIDTH, round(img.height * WIDTH / img.width)), Image.LANCZOS)
    img.save(out / file, optimize=True)
    print(file, img.size)
