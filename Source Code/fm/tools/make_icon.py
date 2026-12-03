"""The app icon: writes assets/wfiles.svg (the design) and assets/wfiles.ico (16 to 256 px) from one list of shapes.

A rust-orange folder with a sheet of paper inside and a white lightning bolt on its front (fast). The ICO is drawn
with Pillow at 4x and scaled down, so no SVG renderer is needed. Run from "Source Code/fm":
    python3 tools/make_icon.py
then copy assets/wfiles.ico to ../installer/wfiles.ico.
"""
from PIL import Image, ImageDraw, ImageFilter
import sys

# (kind, geometry, fill) on a 256 x 256 canvas; a fill is a colour or a vertical gradient (top, bottom)
BACK = ("#B4380B", "#8A2C0C")
FRONT = ("#FDA35A", "#E8590C")
SHAPES = [
    ("rrect", (18, 30, 96, 52, 16), BACK),            # the tab
    ("rrect", (18, 48, 220, 178, 20), BACK),          # the back
    ("rrect", (38, 62, 180, 128, 10), "#FFF4E6"),     # the paper inside
    ("rrect", (38, 62, 180, 10, 5), "#FFE3C4"),       # its top edge
    ("rrect", (18, 92, 220, 142, 22), FRONT),         # the front
    ("rrect", (24, 95, 208, 3, 1.5), "#FFFFFF59"),    # a light edge on the front
    ("poly", [(140, 108), (94, 170), (124, 170), (112, 214), (164, 148), (133, 148), (149, 108)], "#FFFFFF"),  # the bolt
]
SIZES = [16, 20, 24, 32, 40, 48, 64, 128, 256]


def rgba(c):
    c = c.lstrip("#")
    if len(c) == 6:
        c += "FF"
    return tuple(int(c[i:i + 2], 16) for i in (0, 2, 4, 6))


def svg():
    defs, body = [], []
    for i, (kind, g, fill) in enumerate(SHAPES):
        if isinstance(fill, tuple):
            defs.append(f'<linearGradient id="g{i}" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="{fill[0]}"/><stop offset="1" stop-color="{fill[1]}"/></linearGradient>')
            paint = f'url(#g{i})'
        else:
            col = rgba(fill)
            paint = f'#{fill.lstrip("#")[:6]}" fill-opacity="{col[3] / 255:.2f}'
        if kind == "rrect":
            x, y, w, h, r = g
            body.append(f'<rect x="{x}" y="{y}" width="{w}" height="{h}" rx="{r}" fill="{paint}"/>')
        else:
            pts = " ".join(f"{x},{y}" for x, y in g)
            body.append(f'<polygon points="{pts}" stroke-linejoin="round" fill="{paint}"/>')
    shadow = '<filter id="s" x="-10%" y="-10%" width="120%" height="130%"><feDropShadow dx="0" dy="4" stdDeviation="5" flood-opacity="0.28"/></filter>'
    return ('<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 256 256" width="256" height="256">\n'
            f'<defs>{shadow}{"".join(defs)}</defs>\n<g filter="url(#s)">\n' + "\n".join(body) + "\n</g>\n</svg>\n")


def layer(size, kind, g, fill, k):
    mask = Image.new("L", (size, size), 0)
    d = ImageDraw.Draw(mask)
    if kind == "rrect":
        x, y, w, h, r = (v * k for v in g)
        d.rounded_rectangle((x, y, x + w, y + h), radius=r, fill=255)
    else:
        d.polygon([(x * k, y * k) for x, y in g], fill=255)
    if isinstance(fill, tuple):
        top, bot = rgba(fill[0]), rgba(fill[1])
        grad = Image.new("RGBA", (1, size))
        for yy in range(size):
            t = yy / (size - 1)
            grad.putpixel((0, yy), tuple(round(a + (b - a) * t) for a, b in zip(top, bot)))
        paint = grad.resize((size, size))
    else:
        paint = Image.new("RGBA", (size, size), rgba(fill))
    a = paint.getchannel("A")
    paint.putalpha(Image.composite(a, Image.new("L", (size, size), 0), mask))
    return paint, mask


def draw(px):
    k = px * 4 / 256
    big = px * 4
    out = Image.new("RGBA", (big, big), (0, 0, 0, 0))
    union = Image.new("L", (big, big), 0)
    layers = []
    for kind, g, fill in SHAPES:
        lay, m = layer(big, kind, g, fill, k)
        layers.append(lay)
        union = Image.composite(Image.new("L", (big, big), 255), union, m)
    # a soft drop shadow under the whole folder (left out at the smallest sizes, where it only blurs the edge)
    if px >= 32:
        sh = Image.new("RGBA", (big, big), (0, 0, 0, 0))
        sh.putalpha(union.point(lambda v: v * 0.28))
        sh = sh.transform(sh.size, Image.AFFINE, (1, 0, 0, 0, 1, -4 * k), resample=Image.BILINEAR).filter(ImageFilter.GaussianBlur(5 * k))
        out = Image.alpha_composite(out, sh)
    for lay in layers:
        out = Image.alpha_composite(out, lay)
    return out.resize((px, px), Image.LANCZOS)


if __name__ == "__main__":
    base = sys.argv[1] if len(sys.argv) > 1 else "assets"
    open(f"{base}/wfiles.svg", "w").write(svg())
    imgs = [draw(s) for s in SIZES]
    imgs[-1].save(f"{base}/wfiles.ico", format="ICO", sizes=[(s, s) for s in SIZES], append_images=imgs[:-1])
    print("wrote", base)
