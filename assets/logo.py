"""Render the README logo from the kiln entrance animation (requires Pillow with WebP).

    mkdir -p target/kiln-logo
    KILN_LOGO=target/kiln-logo KILN_LOGO_ANIMATED=1 cargo test --locked entrance::tests::logo -- --ignored
    python3 assets/logo.py target/kiln-logo --animate

Omit KILN_LOGO_ANIMATED and --animate to render the static PNGs instead.
"""
import argparse
import struct
from pathlib import Path

from PIL import Image, ImageDraw, ImageFilter

WIDTH = 420
FRAMES = 120
OVERLAP = 18


def render(src, frame, day, animated=False):
    raw = (src / f"{frame}.rgba").read_bytes()
    w, h = struct.unpack("<II", raw[:8])
    img = Image.frombytes("RGBA", (w, h), raw[8:])
    glow = Image.new("RGBA", (w, h))
    dots = Image.new("RGBA", (w, h))
    gd, dd = ImageDraw.Draw(glow), ImageDraw.Draw(dots)
    scale = w / 1200
    for line in (src / f"{frame}.sparks").read_text().splitlines():
        x, y, r, g, b, a = map(float, line.split())
        if day:  # pale embers vanish on white: warm them
            r, g, b = r * 0.5 + 0.47, g * 0.5 + 0.22, b * 0.5 + 0.05
        if animated:
            a *= min(1, max(0, y / (36 * scale)))
        c = tuple(int(min(v, 1) * 255) for v in (r, g, b))
        k = int(255 * min(a, 1))
        for draw, radius, alpha in ((gd, 9 * scale, k // 3), (dd, 3 * scale, k)):
            if alpha:
                draw.ellipse((x - radius, y - radius, x + radius, y + radius), fill=c + (alpha,))
    img = Image.alpha_composite(img, glow.filter(ImageFilter.GaussianBlur(6 * scale)))
    return Image.alpha_composite(img, dots)


def framing(frames):
    # Use one crop for the entire loop, so the masonry never shifts as sparks rise.
    boxes = [img.getchannel("A").point(lambda v: 255 if v > 6 else 0).getbbox() for img in frames]
    w, h = frames[0].size
    pad = w // 50
    return (
        max(min(b[0] for b in boxes) - pad, 0),
        max(min(b[1] for b in boxes) - pad, 0),
        min(max(b[2] for b in boxes) + pad, w),
        min(max(b[3] for b in boxes) + pad, h),
    )


def scaled(img, box, width=WIDTH):
    img = img.crop(box)
    return img.resize((width, round(img.height * width / img.width)), Image.Resampling.LANCZOS)


def animate(src, theme, file):
    frames = [render(src, f"{theme}-{i:03}", theme == "day", animated=True) for i in range(FRAMES + OVERLAP)]
    box = framing(frames)
    frames = [scaled(img, box, width=360) for img in frames]
    # Ease from the tail into the start so the fire keeps moving across the seam.
    for i in range(OVERLAP):
        t = i / OVERLAP
        frames[i] = Image.blend(frames[FRAMES + i], frames[i], t * t * (3 - 2 * t))
    frames[0].save(
        file, save_all=True, append_images=frames[1:FRAMES], loop=0,
        duration=[33, 34, 33] * (FRAMES // 3), quality=80, method=5,
        allow_mixed=True, minimize_size=True,
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("src", type=Path)
    parser.add_argument("--animate", action="store_true")
    args = parser.parse_args()
    out = Path(__file__).resolve().parent
    for theme, name in (("night", "kiln-dark"), ("day", "kiln-light")):
        if args.animate:
            file = out / f"{name}.webp"
            animate(args.src, theme, file)
        else:
            file = out / f"{name}.png"
            img = render(args.src, theme, theme == "day")
            scaled(img, framing([img])).save(file, optimize=True)
        print(file.name)


if __name__ == "__main__":
    main()
