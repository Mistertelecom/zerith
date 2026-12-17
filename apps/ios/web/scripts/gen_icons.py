"""Gera os ícones PNG do PWA (192, 512, maskable 512, apple-touch 180) para o
Zerith: obsidiana profunda + tile safira com o Z. Desenhado em 1024px com
supersampling e reduzido com LANCZOS. Uso: python scripts/gen_icons.py
Requer Pillow (disponível no runtime do projeto)."""

from __future__ import annotations

import math
import os
from PIL import Image, ImageDraw, ImageFilter

HERE = os.path.dirname(os.path.abspath(__file__))
OUT = os.path.join(os.path.dirname(HERE), "public", "icons")
os.makedirs(OUT, exist_ok=True)

S = 1024
SS = 2  # supersampling
W = S * SS


def lerp(a, b, t):
    return tuple(int(round(a[i] + (b[i] - a[i]) * t)) for i in range(3))


def rounded_mask(size, radius):
    m = Image.new("L", (size, size), 0)
    d = ImageDraw.Draw(m)
    d.rounded_rectangle([0, 0, size - 1, size - 1], radius=radius, fill=255)
    return m


def radial_glow(size, cx, cy, r, color, peak=0.5):
    """Glow radial suave (aditivo) em RGBA."""
    layer = Image.new("RGB", (size, size), (0, 0, 0))
    px = layer.load()
    # baixa resolução para performance e depois upscale com blur
    small = 256
    sm = Image.new("RGB", (small, small), (0, 0, 0))
    sp = sm.load()
    for y in range(small):
        for x in range(small):
            dx = (x / small - cx) * size / r
            dy = (y / small - cy) * size / r
            dist = math.sqrt(dx * dx + dy * dy)
            v = max(0.0, 1.0 - dist)
            v = v * v * peak
            sp[x, y] = (int(color[0] * v), int(color[1] * v), int(color[2] * v))
    return sm.resize((size, size), Image.BICUBIC).filter(ImageFilter.GaussianBlur(size * 0.012))


def add_glow(base, glow):
    b = base.load()
    g = glow.load()
    w, h = base.size
    for y in range(h):
        for x in range(w):
            br, bg, bb = b[x, y]
            gr, gg, gb = g[x, y]
            b[x, y] = (min(255, br + gr), min(255, bg + gg), min(255, bb + gb))


def draw_z(size, x0, y0, zsize, color, stroke):
    """Desenha o Z (mesma geometria do logo: M10 10.6 h12 L10 21.4 h12) com
    cantos arredondados, em um canvas RGBA do tamanho `size`."""
    layer = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    d = ImageDraw.Draw(layer)
    sx = zsize / 32.0
    def p(px, py):
        return (x0 + px * sx, y0 + py * sx)
    pts = [p(10, 10.6), p(22, 10.6), p(10, 21.4), p(22, 21.4)]
    w = max(1, int(round(stroke * sx)))
    # segmentos com capsulas nas pontas e juntas arredondadas (quadratic bezier aproximada)
    def seg(a, b):
        d.line([a, b], fill=color, width=w)
        r = w / 2.0
        for c in (a, b):
            d.ellipse([c[0] - r, c[1] - r, c[0] + r, c[1] + r], fill=color)
    seg(pts[0], pts[1])
    seg(pts[1], pts[2])
    seg(pts[2], pts[3])
    return layer


def make_icon(master: int = 1024, maskable: bool = False, rounded: bool = True) -> Image.Image:
    """Cria o ícone mestre 'full-bleed' (fundo cobre o quadrado inteiro)."""
    size = master
    # fundo: gradiente vertical obsidiana #0a1020 -> #05070c
    bg = Image.new("RGB", (size, size), (5, 7, 12))
    px = bg.load()
    for y in range(size):
        t = y / size
        c = lerp((11, 16, 30), (5, 7, 12), min(1.0, t * 1.15))
        for x in range(size):
            px[x, y] = c
    # auroras safira
    add_glow(bg, radial_glow(size, 0.22, 0.14, 0.78, (44, 72, 168), 0.85))
    add_glow(bg, radial_glow(size, 0.9, 0.88, 0.62, (62, 46, 140), 0.5))
    # vinheta sutil
    vg = Image.new("L", (size, size), 0)
    vp = vg.load()
    cx = cy = size / 2
    for y in range(0, size, 2):
        for x in range(0, size, 2):
            d = math.sqrt((x - cx) ** 2 + (y - cy) ** 2) / (size * 0.72)
            v = int(max(0, min(1, (d - 0.45) / 0.65)) * 150)
            for oy in (0, 1):
                for ox in (0, 1):
                    if x + ox < size and y + oy < size:
                        vp[x + ox, y + oy] = v
    bg = Image.composite(Image.new("RGB", (size, size), (0, 0, 0)), bg, vg)

    # tile safira (mesmo gradiente da marca)
    margin = int(size * (0.215 if maskable else 0.145))
    tile = size - margin * 2
    radius = int(tile * 0.31)
    tile_img = Image.new("RGB", (tile, tile), (0, 0, 0))
    tp = tile_img.load()
    c_start, c_mid, c_end = (228, 237, 255), (166, 193, 250), (92, 132, 236)
    for y in range(tile):
        for x in range(tile):
            t = (x / tile) * 0.42 + (y / tile) * 0.58
            if t < 0.42:
                c = lerp(c_start, c_mid, t / 0.42)
            else:
                c = lerp(c_mid, c_end, (t - 0.42) / 0.58)
            tp[x, y] = c
    # brilho superior (sheen)
    sheen = Image.new("L", (tile, tile), 0)
    sp = sheen.load()
    for y in range(tile):
        v = int(max(0.0, 1 - y / (tile * 0.55)) * 90)
        for x in range(tile):
            sp[x, y] = v
    tile_img = Image.composite(Image.new("RGB", (tile, tile), (255, 255, 255)), tile_img, sheen)
    # sombra/glow atrás do tile
    shadow = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    sd = ImageDraw.Draw(shadow)
    sd.rounded_rectangle([margin, margin + int(size * 0.03), margin + tile, margin + tile + int(size * 0.03)], radius=radius, fill=(4, 8, 22, 200))
    shadow = shadow.filter(ImageFilter.GaussianBlur(size * 0.045))
    bg_rgba = bg.convert("RGBA")
    bg_rgba.alpha_composite(shadow)
    # máscara arredondada do tile
    tm = rounded_mask(tile, radius)
    bg_rgba.paste(tile_img, (margin, margin), tm)
    # borda hairline clara
    border = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    bd = ImageDraw.Draw(border)
    bd.rounded_rectangle([margin, margin, margin + tile - 1, margin + tile - 1], radius=radius, outline=(255, 255, 255, 115), width=max(2, int(size * 0.006)))
    bg_rgba.alpha_composite(border)

    # Z obsidiana
    zsize = int(tile * 0.74)
    zx = margin + (tile - zsize) // 2
    zy = margin + (tile - zsize) // 2 - int(size * 0.004)
    z = draw_z(size, zx, zy, zsize, (6, 16, 34, 255), stroke=2.75)
    zs = draw_z(size, zx, zy + int(size * 0.012), zsize, (10, 30, 70, 60), stroke=3.2).filter(ImageFilter.GaussianBlur(size * 0.008))
    bg_rgba.alpha_composite(zs)
    bg_rgba.alpha_composite(z)

    out = bg_rgba.convert("RGB")
    if rounded and not maskable:
        m = rounded_mask(size, int(size * 0.225))
        rounded_out = Image.new("RGBA", (size, size), (0, 0, 0, 0))
        rounded_out.paste(out, (0, 0), m)
        return rounded_out
    return out.convert("RGBA")


def save(img: Image.Image, name: str, px: int, opaque: bool = True):
    small = img.resize((px, px), Image.LANCZOS)
    path = os.path.join(OUT, name)
    if opaque:
        small = small.convert("RGB")
    small.save(path, "PNG", optimize=True)
    print(f"  {name}: {px}x{px} {os.path.getsize(path) // 1024} KB")


def main():
    print("Gerando ícones do Zerith…")
    # mestre full-bleed (para maskable/apple) e versão com cantos arredondados (any)
    full = make_icon(1024, maskable=False, rounded=False)
    rounded = make_icon(1024, maskable=False, rounded=True)
    maskable = make_icon(1024, maskable=True, rounded=False)
    save(rounded, "icon-192.png", 192, opaque=False)
    save(rounded, "icon-512.png", 512, opaque=False)
    save(maskable, "icon-maskable-512.png", 512, opaque=True)
    save(full, "apple-touch-icon.png", 180, opaque=True)
    save(full, "icon-1024.png", 1024, opaque=True)
    print("OK — ícones em", OUT)


if __name__ == "__main__":
    main()
