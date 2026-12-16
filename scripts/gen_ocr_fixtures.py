#!/usr/bin/env python3
"""Génère les images de test OCR (tests/ocr/*.png + texte attendu *.txt).

Usage : python3 scripts/gen_ocr_fixtures.py   (nécessite Pillow et les polices DejaVu)
"""
import random
from pathlib import Path

from PIL import Image, ImageDraw, ImageFilter, ImageFont

OUT = Path(__file__).resolve().parent.parent / "tests" / "ocr"
FONTS = "/usr/share/fonts/truetype/dejavu/"

EN = [
    "The quick brown fox jumps over the lazy dog.",
    "Press any key to continue your journey.",
    "Your inventory is full, drop an item first.",
]
FR = [
    "Le vieux château était plongé dans l'obscurité.",
    "Voulez-vous vraiment quitter la partie ?",
    "Les paramètres ont été enregistrés avec succès.",
]


def font(size, bold=False):
    return ImageFont.truetype(FONTS + ("DejaVuSans-Bold.ttf" if bold else "DejaVuSans.ttf"), size)


def gradient(w, h, a, b):
    img = Image.new("RGB", (w, h))
    px = img.load()
    for y in range(h):
        t = y / max(1, h - 1)
        c = tuple(int(a[i] + (b[i] - a[i]) * t) for i in range(3))
        for x in range(w):
            px[x, y] = c
    return img


def noise_bg(w, h, seed):
    rnd = random.Random(seed)
    small = Image.new("RGB", (w // 16 + 1, h // 16 + 1))
    px = small.load()
    for y in range(small.height):
        for x in range(small.width):
            px[x, y] = (rnd.randint(40, 200), rnd.randint(60, 180), rnd.randint(30, 160))
    return small.resize((w, h), Image.BICUBIC).filter(ImageFilter.GaussianBlur(3))


def draw_lines(img, lines, f, fill, x=20, y=20, gap=1.6, stroke=0, stroke_fill=None):
    d = ImageDraw.Draw(img)
    for i, line in enumerate(lines):
        d.text((x, y + i * f.size * gap), line, font=f, fill=fill,
               stroke_width=stroke, stroke_fill=stroke_fill)


def save(name, img, lines):
    img.save(OUT / f"{name}.png", optimize=True)
    (OUT / f"{name}.txt").write_text("\n".join(lines) + "\n", encoding="utf-8")


def main():
    OUT.mkdir(parents=True, exist_ok=True)
    W = 620

    img = Image.new("RGB", (W, 130), "white")
    draw_lines(img, EN, font(16), "black")
    save("01_black_on_white", img, EN)

    img = Image.new("RGB", (W, 130), (32, 33, 36))
    draw_lines(img, EN, font(15), (230, 230, 230))
    save("02_light_on_dark", img, EN)

    img = gradient(W, 130, (10, 20, 70), (40, 80, 150))
    draw_lines(img, FR, font(15), (240, 220, 160))
    save("03_game_gradient_fr", img, FR)

    img = Image.new("RGB", (W, 90), (225, 225, 228))
    draw_lines(img, EN, font(11), (120, 120, 125), gap=1.5)
    save("04_small_low_contrast", img, EN)

    sub = ["Where were you last night?", "I waited for hours."]
    img = noise_bg(W, 110, 7)
    draw_lines(img, sub, font(20, True), (255, 230, 0), x=60, y=15, stroke=2, stroke_fill="black")
    save("05_subtitle_outline", img, sub)

    img = Image.new("RGB", (W, 130), (20, 70, 40))
    draw_lines(img, FR, font(15), (230, 80, 80))
    save("06_red_on_green_fr", img, FR)

    menu = ["New Game", "Load Game", "Settings", "Quit"]
    img = Image.new("RGB", (260, 200), (15, 15, 20))
    d = ImageDraw.Draw(img)
    for i, item in enumerate(menu):
        y = 18 + i * 44
        if i == 1:
            d.rectangle([10, y - 6, 250, y + 28], fill=(200, 170, 60))
            d.text((24, y), item, font=font(18), fill=(15, 15, 20))
        else:
            d.text((24, y), item, font=font(18), fill=(200, 200, 210))
    save("07_menu_highlight", img, menu)

    img = Image.new("RGB", (W, 130), (32, 33, 36))
    draw_lines(img, EN, font(15), (230, 230, 230))
    img = img.resize((W // 2, 65), Image.BILINEAR).resize((W, 130), Image.BILINEAR)
    save("08_blurry_dark", img, EN)

    img = Image.new("RGB", (W, 80), (30, 30, 30))
    draw_lines(img, EN, font(10), (200, 200, 200), x=8, y=8, gap=1.5)
    save("09_tiny_dark", img, EN)

    img = noise_bg(W, 130, 11)
    draw_lines(img, EN, font(16, True), (255, 255, 255))
    save("10_white_on_busy", img, EN)

    import io
    img = Image.new("RGB", (W, 130), (45, 40, 60))
    draw_lines(img, FR, font(14), (210, 200, 255))
    buf = io.BytesIO()
    img.save(buf, "JPEG", quality=35)
    img = Image.open(buf).convert("RGB")
    save("11_jpeg_dark_fr", img, FR)

    hud = ["Quest updated", "Find the old lighthouse", "Gold 1250"]
    img = noise_bg(W, 120, 3)
    d = ImageDraw.Draw(img, "RGBA")
    d.rectangle([10, 10, 330, 110], fill=(0, 0, 0, 140))
    draw_lines(img, hud, font(17), (235, 235, 235), x=22, y=18, gap=1.7)
    save("12_hud_translucent", img, hud)

    # --- Cas plus durs, proches d'écrans réels ---
    free = "/usr/share/fonts/truetype/freefont/"

    # Lissage sous-pixel (ClearType) : franges colorées autour des lettres.
    f3 = ImageFont.truetype(FONTS + "DejaVuSans.ttf", 13)
    # Texte étiré x3 en largeur puis chaque triplet de colonnes devient R, G, B.
    wide = Image.new("L", (W, 130), 255)
    ImageDraw.Draw(wide).text((20, 20), "\n".join(EN), font=f3, fill=0, spacing=11)
    wide = wide.resize((W * 3, 130), Image.BICUBIC)
    px = wide.load()
    img = Image.new("RGB", (W, 130))
    out = img.load()
    for y in range(130):
        for x in range(W):
            out[x, y] = (px[3 * x, y], px[3 * x + 1, y], px[3 * x + 2, y])
    save("13_cleartype_small", img, EN)

    img = Image.new("RGB", (W, 120), (250, 248, 240))
    serif = ImageFont.truetype(free + "FreeSerifItalic.ttf", 15)
    draw_lines(img, FR, serif, (40, 30, 20))
    save("14_serif_italic_fr", img, FR)

    img = noise_bg(W, 120, 21)
    draw_lines(img, EN, font(14), (250, 250, 250))
    save("15_light_on_photo", img, EN)

    img = Image.new("RGB", (W, 70), "white")
    draw_lines(img, EN, font(9), (60, 60, 60), x=6, y=6, gap=1.5)
    save("16_tiny_9px", img, EN)

    # Police pixel sans lissage, agrandie x2 (jeux rétro).
    small = Image.new("RGB", (W // 2, 70), (20, 20, 60))
    ds = ImageDraw.Draw(small)
    ds.fontmode = "1"
    for i, line in enumerate(EN):
        ds.text((8, 8 + i * 18), line, font=font(11), fill=(255, 255, 255))
    img = small.resize((W, 140), Image.NEAREST)
    save("17_pixel_font", img, EN)

    # Boîte de dialogue : cadre collé au texte (lu parfois comme « | » ou « l »).
    dlg = ["Merchant: Welcome, traveler!", "Would you like to see my wares?"]
    img = Image.new("RGB", (460, 110), (10, 10, 10))
    d = ImageDraw.Draw(img)
    d.rectangle([6, 6, 453, 103], outline=(220, 220, 220), width=3)
    draw_lines(img, dlg, font(17), (240, 240, 240), x=16, y=20, gap=1.8)
    save("18_dialog_frame", img, dlg)


if __name__ == "__main__":
    main()
