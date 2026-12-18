"""Draws the two CNF-KittyGasm icons: the launcher's black kitty with a red bowtie,
and the game's black kitty in police aviator glasses. Writes .ico and preview .png files."""
import math
import sys
from pathlib import Path

from PIL import Image, ImageDraw, ImageFilter

S = 1024  # drawing canvas; the icon sizes are made from it
OUT = Path(sys.argv[1]) if len(sys.argv) > 1 else Path(__file__).parent

FUR = (24, 23, 30, 255)
FUR_LIGHT = (52, 50, 64, 255)
RIM = (92, 90, 110, 255)
EAR_PINK = (240, 140, 170, 255)
NOSE = (245, 130, 165, 255)
EYE = (190, 230, 70, 255)
EYE_DEEP = (120, 175, 40, 255)


def head_mask() -> Image.Image:
    m = Image.new("L", (S, S), 0)
    d = ImageDraw.Draw(m)
    # ears, tips rounded
    for side in (-1, 1):
        cx = 512
        tip = (cx + side * 275, 175)
        base_out = (cx + side * 345, 480)
        base_in = (cx + side * 55, 345)
        d.polygon([base_out, tip, base_in], fill=255)
    # head and full cheeks
    d.ellipse([170, 290, 854, 870], fill=255)
    d.ellipse([130, 500, 520, 880], fill=255)
    d.ellipse([504, 500, 894, 880], fill=255)
    return m.filter(ImageFilter.GaussianBlur(22)).point(lambda v: 255 if v > 127 else 0)


def kitty(eyes_open: bool = True) -> Image.Image:
    img = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    mask = head_mask()
    # light rim so a black cat still shows on a dark taskbar
    rim = mask.filter(ImageFilter.MaxFilter(25))
    img.paste(Image.new("RGBA", (S, S), RIM), (0, 0), rim)
    img.paste(Image.new("RGBA", (S, S), FUR), (0, 0), mask)
    # soft sheen on the forehead
    sheen = Image.new("L", (S, S), 0)
    ImageDraw.Draw(sheen).ellipse([300, 330, 724, 560], fill=90)
    sheen = sheen.filter(ImageFilter.GaussianBlur(60))
    sheen = Image.composite(sheen, Image.new("L", (S, S), 0), mask)
    img.paste(Image.new("RGBA", (S, S), FUR_LIGHT), (0, 0), sheen)

    d = ImageDraw.Draw(img)
    # inner ears
    for side in (-1, 1):
        cx = 512
        d.polygon(
            [(cx + side * 285, 425), (cx + side * 262, 250), (cx + side * 135, 352)],
            fill=EAR_PINK,
        )
    if eyes_open:
        for side in (-1, 1):
            ex, ey = 512 + side * 140, 585
            d.ellipse([ex - 78, ey - 88, ex + 78, ey + 88], fill=EYE_DEEP)
            d.ellipse([ex - 70, ey - 80, ex + 70, ey + 70], fill=EYE)
            d.ellipse([ex - 30, ey - 66, ex + 30, ey + 70], fill=(10, 10, 14, 255))
            d.ellipse([ex - 44 + side * 6, ey - 60, ex + 2 + side * 6, ey - 14], fill=(255, 255, 255, 255))
            d.ellipse([ex + 18, ey + 22, ex + 38, ey + 42], fill=(255, 255, 255, 230))
    # nose and mouth
    d.polygon([(470, 690), (554, 690), (512, 735)], fill=NOSE)
    d.ellipse([470, 676, 554, 704], fill=NOSE)
    d.arc([436, 700, 514, 790], start=20, end=160, fill=(150, 145, 165, 255), width=12)
    d.arc([510, 700, 588, 790], start=20, end=160, fill=(150, 145, 165, 255), width=12)
    # whiskers
    for side in (-1, 1):
        for dy, tilt in ((-18, -40), (18, 0), (54, 40)):
            x0 = 512 + side * 180
            d.line([(x0, 720 + dy), (x0 + side * 300, 720 + dy + tilt)], fill=(205, 205, 215, 255), width=10)
    return img


def bowtie(img: Image.Image) -> Image.Image:
    d = ImageDraw.Draw(img)
    cx, cy = 512, 885
    red, dark, shine = (214, 36, 44, 255), (150, 20, 28, 255), (245, 110, 110, 255)
    outline = (60, 8, 12, 255)
    for side in (-1, 1):
        wing = [(cx, cy), (cx + side * 190, cy - 105), (cx + side * 215, cy), (cx + side * 190, cy + 105)]
        d.polygon(wing, fill=red, outline=outline, width=10)
        d.polygon([(cx, cy), (cx + side * 160, cy + 60), (cx + side * 190, cy + 92)], fill=dark)
        d.line([(cx + side * 60, cy - 40), (cx + side * 150, cy - 82)], fill=shine, width=14)
    d.rounded_rectangle([cx - 52, cy - 58, cx + 52, cy + 58], radius=22, fill=red, outline=outline, width=10)
    d.line([(cx - 20, cy - 34), (cx + 14, cy - 40)], fill=shine, width=10)
    return img


def lens_points(cx: float, cy: float, side: int, scale: float = 1.0):
    """An aviator lens: flat-ish top, deep teardrop droop toward the nose."""
    rx, ry = 128 * scale, 100 * scale
    pts = []
    for i in range(180):
        t = 2 * math.pi * i / 180
        x = math.cos(t)
        y = math.sin(t)
        if y > 0:  # lower half droops, most on the nose side
            inner = (1 - side * x) / 2  # 1 at the nose, 0 at the temple
            y *= 1.0 + 0.55 * inner
        else:
            y *= 0.72
        pts.append((cx + rx * x, cy + ry * y))
    return pts


def aviators(img: Image.Image) -> Image.Image:
    frame = (200, 206, 216, 255)
    frame_dark = (110, 116, 128, 255)
    centers = {-1: (350, 570), 1: (674, 570)}
    # lens fill: mirrored gradient, sky to warm horizon
    grad = Image.new("RGBA", (S, S))
    gd = ImageDraw.Draw(grad)
    for y in range(470, 770):
        f = (y - 470) / 300
        if f < 0.55:
            k = f / 0.55
            col = (int(20 + 30 * k), int(40 + 60 * k), int(70 + 90 * k), 255)
        else:
            k = (f - 0.55) / 0.45
            col = (int(50 + 170 * k), int(100 + 80 * k), int(160 - 90 * k), 255)
        gd.line([(0, y), (S, y)], fill=col)
    lens_mask = Image.new("L", (S, S), 0)
    lm = ImageDraw.Draw(lens_mask)
    for side, (cx, cy) in centers.items():
        lm.polygon(lens_points(cx, cy, side), fill=255)
    img.paste(grad, (0, 0), lens_mask)
    # glints
    glint = Image.new("L", (S, S), 0)
    gl = ImageDraw.Draw(glint)
    for side, (cx, cy) in centers.items():
        gl.polygon([(cx - 80, cy - 40), (cx - 45, cy - 66), (cx + 20, cy + 50), (cx - 15, cy + 78)], fill=110)
    glint = Image.composite(glint, Image.new("L", (S, S), 0), lens_mask)
    img.paste(Image.new("RGBA", (S, S), (255, 255, 255, 255)), (0, 0), glint)

    ring = lens_mask.filter(ImageFilter.MaxFilter(19))
    ring = Image.composite(ring, Image.new("L", (S, S), 0), lens_mask.point(lambda v: 255 - v))
    img.paste(Image.new("RGBA", (S, S), frame), (0, 0), ring)
    d = ImageDraw.Draw(img)
    for side, (cx, cy) in centers.items():
        # temple arms to the sides of the head
        d.line([(cx + side * 126, cy - 30), (cx + side * 200, cy - 52)], fill=frame, width=18)
    # double bridge, the aviator look
    d.line([(350 + 95, 512), (674 - 95, 512)], fill=frame, width=16)
    d.arc([472, 545, 552, 625], start=200, end=340, fill=frame, width=14)
    return img


def save(img: Image.Image, name: str) -> None:
    img.save(OUT / f"{name}.png")
    sizes = [256, 128, 64, 48, 40, 32, 24, 20, 16]
    frames = []
    for n in sizes:
        f = img.resize((n, n), Image.LANCZOS)
        if n <= 32:  # keep small sizes crisp
            f = f.filter(ImageFilter.UnsharpMask(radius=0.6, percent=60, threshold=1))
        frames.append(f)
    frames[0].save(OUT / f"{name}.ico", format="ICO", sizes=[(n, n) for n in sizes], append_images=frames[1:])
    print(OUT / f"{name}.ico")


OUT.mkdir(parents=True, exist_ok=True)
save(bowtie(kitty()), "kitty-bowtie")
save(aviators(kitty(eyes_open=False)), "kitty-aviators")
