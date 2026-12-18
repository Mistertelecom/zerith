#!/usr/bin/env python3
"""Gera os ícones do PWA/app com o mark monocromático do Zerith Desktop.

Quadrado preto (#08090c) com o quadrado branco arredondado e o Z preto —
o mesmo mark de `crates/zerith-desktop/icons/logo-white.svg`. Sem gradiente,
sem azul. Saída em `public/icons/` (icon-192, icon-512, icon-maskable-512,
apple-touch-icon 180, icon-1024).

Uso: python scripts/gen_icons.py
"""
from pathlib import Path
from PIL import Image, ImageDraw

OUT = Path(__file__).resolve().parent.parent / "public" / "icons"
OUT.mkdir(parents=True, exist_ok=True)

BG = (8, 9, 12, 255)
WHITE = (255, 255, 255, 255)
INK = (8, 9, 12, 255)


def render(size: int, *, maskable: bool = False) -> Image.Image:
    """Desenha em 1024 e reduz com LANCZOS para bordas suaves."""
    S = 1024
    img = Image.new("RGBA", (S, S), BG)
    d = ImageDraw.Draw(img)

    # área segura: maskable precisa do mark dentro do círculo de 80%
    if maskable:
        tile = int(S * 0.52)
    else:
        tile = int(S * 0.74)
    x0 = (S - tile) // 2
    y0 = (S - tile) // 2
    radius = int(tile * 0.28)
    d.rounded_rectangle([x0, y0, x0 + tile, y0 + tile], radius=radius, fill=WHITE)

    # traço Z: M10 10.6 h12 L10 21.4 h12 no viewBox 32x32 do mark
    def pt(px: float, py: float):
        return (x0 + tile * px / 32.0, y0 + tile * py / 32.0)

    p1 = pt(10.2, 10.7)
    p2 = pt(21.8, 10.7)
    p3 = pt(10.2, 21.3)
    p4 = pt(21.8, 21.3)
    width = max(2, int(tile * 0.094))
    # segmentos do Z com pontas arredondadas
    for a, b in ((p1, p2), (p2, p3), (p3, p4)):
        d.line([a, b], fill=INK, width=width)
        r = width / 2.0
        for c in (a, b):
            d.ellipse([c[0] - r, c[1] - r, c[0] + r, c[1] + r], fill=INK)

    return img.resize((size, size), Image.LANCZOS)


def main() -> None:
    targets = [
        ("icon-192.png", 192, False),
        ("icon-512.png", 512, False),
        ("icon-maskable-512.png", 512, True),
        ("apple-touch-icon.png", 180, False),
        ("icon-1024.png", 1024, False),
    ]
    for name, size, maskable in targets:
        render(size, maskable=maskable).save(OUT / name, "PNG", optimize=True)
        print(f"OK {name} ({size}x{size})")


if __name__ == "__main__":
    main()
