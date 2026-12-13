"""Makes Siege Music's logo from assets/logo-source.png: a circle cropped on the face,
with a thin light rim so it holds against dark and light backgrounds.

    python scripts/logo.py   writes assets/logo.png (1024), assets/logo.ico and
                             assets/logo-{32,64,128}.rgba (raw straight RGBA the app embeds)
"""
import os

from PIL import Image, ImageDraw, ImageEnhance

HERE = os.path.dirname(__file__)
OUT = os.path.join(HERE, "..", "assets")
S = 1024
# the square to crop from the source (x, y, side), centred on the face
CROP = (130, 40, 600)


def make():
    src = Image.open(os.path.join(OUT, "logo-source.png")).convert("RGB")
    x, y, side = CROP
    sq = src.crop((x, y, x + side, y + side)).resize((S, S), Image.LANCZOS)
    # a touch more contrast and colour so it survives being shrunk to 16-32 px
    sq = ImageEnhance.Contrast(sq).enhance(1.15)
    sq = ImageEnhance.Color(sq).enhance(1.15)
    # circle, antialiased (drawn 4x, then shrunk)
    big = Image.new("L", (S * 4, S * 4), 0)
    ImageDraw.Draw(big).ellipse((0, 0, S * 4 - 1, S * 4 - 1), fill=255)
    mask = big.resize((S, S), Image.LANCZOS)
    out = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    out.paste(sq, (0, 0), mask)
    # rim
    rim = Image.new("RGBA", (S * 4, S * 4), (0, 0, 0, 0))
    w = 4 * 22
    ImageDraw.Draw(rim).ellipse((w // 2, w // 2, S * 4 - w // 2, S * 4 - w // 2), outline=(190, 200, 255, 230), width=w)
    out = Image.alpha_composite(out, rim.resize((S, S), Image.LANCZOS))
    return out


def main():
    # the launch picture (src/splash.rs): the whole painting, as JPEG (the app decodes JPEG)
    Image.open(os.path.join(OUT, "logo-source.png")).convert("RGB").save(os.path.join(OUT, "splash.jpg"), quality=90)
    im = make()
    im.save(os.path.join(OUT, "logo.png"))
    sizes = [16, 24, 32, 48, 64, 128, 256]
    im.save(os.path.join(OUT, "logo.ico"), sizes=[(s, s) for s in sizes])
    for s in (32, 64, 128):
        with open(os.path.join(OUT, f"logo-{s}.rgba"), "wb") as f:
            f.write(im.resize((s, s), Image.LANCZOS).tobytes())
    # preview: every size on the app's dark background
    sheet = Image.new("RGBA", (sum(sizes) + 10 * (len(sizes) + 1), 276), (15, 15, 15, 255))
    x = 10
    for s in sizes:
        sheet.alpha_composite(im.resize((s, s), Image.LANCZOS), (x, 10))
        x += s + 10
    os.makedirs(os.path.join(HERE, "..", "target"), exist_ok=True)
    sheet.save(os.path.join(HERE, "..", "target", "logo-sheet.png"))


if __name__ == "__main__":
    main()
