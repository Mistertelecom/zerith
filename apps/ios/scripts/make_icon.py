#!/usr/bin/env python3
"""Gera o ícone do app Zerith, o logo do launch screen e os Contents.json.

Linguagem visual: **Zerith Desktop** (tokens.css / logo-white.svg). Dark é
obsidiana/preto `#08090C` com tinta branca e acento monocromático — sem
gradientes, sem glow, sem azul decorativo. A marca é o Z do símbolo oficial
(`M10 10.5h12L10 21.5h12`, traço 2.6, pontas/junções redondas) em tinta
obsidiana `#08090C` sobre um tile branco arredondado, como em
`crates/zerith-desktop/icons/logo-white.svg` e no `BrandMark` do app web
redesenhado (`--mark-bg: #ffffff`, `--mark-fg: #08090c`).

Saída (versionada no repositório):
  apps/ios/Zerith/Assets.xcassets/AppIcon.appiconset/   PNGs opacos (RGB, sem alpha)
  apps/ios/Zerith/Assets.xcassets/LaunchLogo.imageset/  PNGs opacos (RGB) com fundo #08090C

AppIcon (1024 unidades, full-bleed):
  - fundo #08090C (obsidiana, --bg-base);
  - hairline rounded-square discreta (rgba branco ~12%) em volta do tile;
  - tile branco #FFFFFF arredondado com ~68% do canvas (lado 700, raio 197 =
    9/32 do lado, o mesmo raio do logo do desktop);
  - Z em tinta obsidiana #08090C (--mark-fg; ~preto) com as proporções do ícone do desktop (Z externo ~54% do
    tile, traço ~10% do tile), centrado.
  Tudo chapado/monocromático. 1024×1024 RGB opaco (App Store rejeita alpha).

LaunchLogo (220 unidades, RGB opaco):
  - fundo #08090C (casa exatamente com LaunchBackground.colorset; por isso é
    RGB opaco e não RGBA: sem franja de alpha e sem "glow");
  - o mesmo tile branco + Z em tinta obsidiana, centralizado (tile 164, ~75% do canvas).
  É usado no UILaunchScreen (fundo #08090C + imagem) e no SplashView (mesma
  imagem 220×220 sobre a mesma cor) — transição contínua, sem flash.

Dependência: apenas Pillow (sem numpy). Exemplo neste workspace:
  C:/Python315/python.exe apps/ios/scripts/make_icon.py
  (ou `python3 apps/ios/scripts/make_icon.py` num Mac/Linux com Pillow)

O desenho é feito em coordenadas de 1024 unidades (AppIcon) / 220 unidades
(LaunchLogo) com supersampling (4x; 2x para o 1024) e reduzido com LANCZOS.
"""
from __future__ import annotations

import json
import sys
from pathlib import Path

try:
    from PIL import Image, ImageDraw
except Exception as exc:  # pragma: no cover - mensagem amigável
    print("ERRO: este script precisa de Pillow (pip install pillow). Detalhe:", exc, file=sys.stderr)
    raise SystemExit(1)

ROOT = Path(__file__).resolve().parent.parent
ASSETS = ROOT / "Zerith" / "Assets.xcassets"
ICON_DIR = ASSETS / "AppIcon.appiconset"
LAUNCH_DIR = ASSETS / "LaunchLogo.imageset"

# Paleta do Zerith Desktop (dark).
OBSIDIAN = (8, 9, 12)       # --bg-base #08090C
WHITE = (255, 255, 255)     # --accent / logo tile
Z_INK = (8, 9, 12)          # Z sobre o tile branco: --mark-fg do BrandMark (= obsidiana, ~preto)
HAIRLINE = (38, 40, 45)     # ~branco 12% composto sobre #08090C

# (idiom, size, scale, filename)
ICON_ENTRIES = [
    ("iphone", "20x20", "2x", "AppIcon-iphone-20@2x.png"),
    ("iphone", "20x20", "3x", "AppIcon-iphone-20@3x.png"),
    ("iphone", "29x29", "2x", "AppIcon-iphone-29@2x.png"),
    ("iphone", "29x29", "3x", "AppIcon-iphone-29@3x.png"),
    ("iphone", "40x40", "2x", "AppIcon-iphone-40@2x.png"),
    ("iphone", "40x40", "3x", "AppIcon-iphone-40@3x.png"),
    ("iphone", "60x60", "2x", "AppIcon-iphone-60@2x.png"),
    ("iphone", "60x60", "3x", "AppIcon-iphone-60@3x.png"),
    ("ipad", "20x20", "1x", "AppIcon-ipad-20@1x.png"),
    ("ipad", "20x20", "2x", "AppIcon-ipad-20@2x.png"),
    ("ipad", "29x29", "1x", "AppIcon-ipad-29@1x.png"),
    ("ipad", "29x29", "2x", "AppIcon-ipad-29@2x.png"),
    ("ipad", "40x40", "1x", "AppIcon-ipad-40@1x.png"),
    ("ipad", "40x40", "2x", "AppIcon-ipad-40@2x.png"),
    ("ipad", "76x76", "1x", "AppIcon-ipad-76@1x.png"),
    ("ipad", "76x76", "2x", "AppIcon-ipad-76@2x.png"),
    ("ipad", "83.5x83.5", "2x", "AppIcon-ipad-83.5@2x.png"),
    ("ios-marketing", "1024x1024", "1x", "AppIcon-1024.png"),
]

LAUNCH_LOGOS = [
    ("1x", "LaunchLogo.png", 220),
    ("2x", "LaunchLogo@2x.png", 440),
    ("3x", "LaunchLogo@3x.png", 660),
]


# --------------------------------------------------------------------------- #
# Geometria da marca (mesma proporção no AppIcon e no LaunchLogo)
# --------------------------------------------------------------------------- #

# Tile branco: lado = 68.36% do canvas do ícone (700/1024), raio = 9/32 do lado
# (o mesmo rx do logo/favicon do desktop). No LaunchLogo o tile é 164/220.
TILE_RATIO = 700.0 / 1024.0
TILE_RADIUS_RATIO = 9.0 / 32.0

# Z do desktop (medido em crates/zerith-desktop/icons/icon.png): o Z externo
# ocupa ~54% do tile e o traço ~10% do tile; o miolo é praticamente quadrado.
Z_WIDTH_RATIO = 0.538       # largura externa do Z / lado do tile
Z_STROKE_RATIO = 0.102      # espessura do traço / lado do tile

# Hairline em volta do tile no AppIcon (coordenadas de 1024 unidades).
FRAME_INSET = 36.0           # distância entre o tile e a hairline
FRAME_WIDTH = 2.0


def _z_geometry(center_x: float, center_y: float, tile_side: float) -> tuple[float, float, float, float, float]:
    """Devolve (x1, y1, x2, y2, stroke) do Z para um tile de lado `tile_side`."""
    stroke = Z_STROKE_RATIO * tile_side
    outer = Z_WIDTH_RATIO * tile_side
    inner = outer - stroke
    half = inner / 2.0
    return (center_x - half, center_y - half, center_x + half, center_y + half, stroke)


def _draw_z(draw: ImageDraw.ImageDraw, x1: float, y1: float, x2: float, y2: float, stroke: float, fill) -> None:
    """Z da marca: M x1,y1 h(x2-x1) L x1,y2 h(x2-x1), com pontas/junções redondas."""
    pts = [(x1, y1), (x2, y1), (x1, y2), (x2, y2)]
    w = max(1, int(round(stroke)))
    draw.line(pts, fill=fill, width=w, joint="curve")
    r = w / 2.0
    for px, py in pts:
        draw.ellipse([px - r, py - r, px + r, py + r], fill=fill)


def _rounded(draw: ImageDraw.ImageDraw, box: tuple[float, float, float, float], radius: float, **kwargs) -> None:
    draw.rounded_rectangle([round(v) for v in box], radius=round(radius), **kwargs)


# --------------------------------------------------------------------------- #
# App icon (1024 unidades → full-bleed, RGB opaco)
# --------------------------------------------------------------------------- #

def render_app_icon(size: int) -> Image.Image:
    ss = 4 if size <= 180 else 2
    width = size * ss
    f = width / 1024.0

    img = Image.new("RGB", (width, width), OBSIDIAN)
    draw = ImageDraw.Draw(img)

    # 1) Hairline rounded-square discreta em volta do tile (linguagem do desktop:
    #    superfícies chapadas separadas por hairlines).
    frame_inset = FRAME_INSET * f
    frame_radius = (TILE_RADIUS_RATIO * 700.0 + FRAME_INSET) * f
    _rounded(
        draw,
        (frame_inset, frame_inset, width - frame_inset, width - frame_inset),
        frame_radius,
        outline=HAIRLINE,
        width=max(1, round(FRAME_WIDTH * f)),
    )

    # 2) Tile branco arredondado (~68% do canvas).
    tile_side = width * TILE_RATIO
    tile_origin = (width - tile_side) / 2.0
    tile_box = (tile_origin, tile_origin, tile_origin + tile_side, tile_origin + tile_side)
    _rounded(draw, tile_box, tile_side * TILE_RADIUS_RATIO, fill=WHITE)

    # 3) Z escuro, centrado no tile.
    center = width / 2.0
    x1, y1, x2, y2, stroke = _z_geometry(center, center, tile_side)
    _draw_z(draw, x1, y1, x2, y2, stroke, Z_INK)

    # 4) Reduz com LANCZOS; RGB garante ausência de canal alpha (App Store).
    return img.resize((size, size), Image.Resampling.LANCZOS)


# --------------------------------------------------------------------------- #
# LaunchLogo (220 unidades → RGB opaco com fundo obsidiana, casa com LaunchBackground)
# --------------------------------------------------------------------------- #

def render_launch_logo(size: int) -> Image.Image:
    unit = 220.0
    ss = 4
    width = size * ss
    f = width / unit

    img = Image.new("RGB", (width, width), OBSIDIAN)
    draw = ImageDraw.Draw(img)

    # Tile branco: 164/220 do canvas (~74,5%), centrado; mesmo raio 9/32 do lado.
    tile_side = 164.0 * f
    tile_origin = (width - tile_side) / 2.0
    tile_box = (tile_origin, tile_origin, tile_origin + tile_side, tile_origin + tile_side)
    _rounded(draw, tile_box, tile_side * TILE_RADIUS_RATIO, fill=WHITE)

    # Mesmo Z escuro do ícone, nas mesmas proporções.
    center = width / 2.0
    x1, y1, x2, y2, stroke = _z_geometry(center, center, tile_side)
    _draw_z(draw, x1, y1, x2, y2, stroke, Z_INK)

    return img.resize((size, size), Image.Resampling.LANCZOS)


# --------------------------------------------------------------------------- #
# Verificação
# --------------------------------------------------------------------------- #

def _lum(pixel) -> float:
    return sum(pixel[:3]) / 3.0


def _min_around(img: Image.Image, x: int, y: int, radius: int = 1) -> float:
    w, h = img.size
    best = 255.0
    for dx in range(-radius, radius + 1):
        for dy in range(-radius, radius + 1):
            px = min(max(x + dx, 0), w - 1)
            py = min(max(y + dy, 0), h - 1)
            best = min(best, _lum(img.getpixel((px, py))))
    return best


def _check_monochrome_mark(path: Path, expected: int, label: str, tile_origin_ratio: float, tile_side_ratio: float) -> list[str]:
    """Confere: PNG RGB opaco, fundo #08090C, tile branco, Z escuro, sem azul."""
    problems: list[str] = []
    if not path.exists():
        return [f"{label} ausente: {path.name}"]
    try:
        with Image.open(path) as im:
            if im.format != "PNG":
                problems.append(f"{label}: formato {im.format} (esperado PNG)")
            if im.size != (expected, expected):
                problems.append(f"{label}: tamanho {im.size} != {(expected, expected)}")
            if im.mode != "RGB":
                problems.append(f"{label}: modo {im.mode} (esperado RGB opaco, sem alpha)")
            rgb = im.convert("RGB")
    except Exception as exc:  # noqa: BLE001
        return [f"{label}: não foi possível abrir ({exc})"]

    # Canto = obsidiana #08090C.
    corner = rgb.getpixel((0, 0))
    if corner != OBSIDIAN:
        problems.append(f"{label}: canto {corner} != obsidiana {OBSIDIAN}")

    # Amostra na lateral esquerda do tile (fora do Z) = branco puro.
    sx = int(round(expected * (tile_origin_ratio + 0.15 * tile_side_ratio)))
    sy = expected // 2
    sample = rgb.getpixel((sx, sy))
    if min(sample) < 245:
        problems.append(f"{label}: amostra do tile em ({sx},{sy}) = {sample}, esperado branco")

    # Centro (a diagonal do Z passa pelo centro) = preto.
    cx, cy = expected // 2, expected // 2
    if _min_around(rgb, cx, cy) > 70:
        problems.append(f"{label}: centro não é Z escuro (lum mínima 3x3 = {_min_around(rgb, cx, cy):.0f})")

    # Monocromático: nenhum pixel com desvio azul relevante (B - R grande).
    small = rgb.resize((64, 64), Image.Resampling.BILINEAR)
    worst_blue = 0
    for y in range(small.height):
        for x in range(small.width):
            px = small.getpixel((x, y))
            worst_blue = max(worst_blue, px[2] - px[0])
    if worst_blue > 12:
        problems.append(f"{label}: detectado tint azul (B-R máx = {worst_blue}); a arte deve ser monocromática")

    return problems


def verify(icon_sizes: dict[str, int], launch_sizes: dict[str, int]) -> list[str]:
    problems: list[str] = []
    for _, _, _, filename in ICON_ENTRIES:
        problems += _check_monochrome_mark(ICON_DIR / filename, icon_sizes[filename], f"AppIcon {filename}", 162.0 / 1024.0, 700.0 / 1024.0)
    for _, filename, expected in LAUNCH_LOGOS:
        problems += _check_monochrome_mark(LAUNCH_DIR / filename, launch_sizes[filename], f"LaunchLogo {filename}", 28.0 / 220.0, 164.0 / 220.0)
    return problems


# --------------------------------------------------------------------------- #
# Main
# --------------------------------------------------------------------------- #

def main() -> int:
    ICON_DIR.mkdir(parents=True, exist_ok=True)
    LAUNCH_DIR.mkdir(parents=True, exist_ok=True)

    icon_sizes: dict[str, int] = {}
    rendered: dict[int, Image.Image] = {}
    for idiom, size, scale, filename in ICON_ENTRIES:
        points = float(size.split("x")[0])
        pixels = int(round(points * float(scale[:-1])))
        icon_sizes[filename] = pixels
        if pixels not in rendered:
            rendered[pixels] = render_app_icon(pixels)
            print(f"  renderizado AppIcon {pixels}x{pixels}")
        rendered[pixels].save(ICON_DIR / filename, format="PNG", optimize=True)

    icon_contents = {
        "images": [
            {"filename": filename, "idiom": idiom, "scale": scale, "size": size}
            for idiom, size, scale, filename in ICON_ENTRIES
        ],
        "info": {"author": "xcode", "version": 1},
    }
    (ICON_DIR / "Contents.json").write_text(json.dumps(icon_contents, indent=2) + "\n", encoding="utf-8")

    launch_sizes: dict[str, int] = {}
    for scale, filename, pixels in LAUNCH_LOGOS:
        launch_sizes[filename] = pixels
        render_launch_logo(pixels).save(LAUNCH_DIR / filename, format="PNG", optimize=True)
        print(f"  renderizado LaunchLogo {pixels}x{pixels} ({scale})")

    launch_contents = {
        "images": [
            {"filename": filename, "idiom": "universal", "scale": scale}
            for scale, filename, _ in LAUNCH_LOGOS
        ],
        "info": {"author": "xcode", "version": 1},
    }
    (LAUNCH_DIR / "Contents.json").write_text(json.dumps(launch_contents, indent=2) + "\n", encoding="utf-8")

    problems = verify(icon_sizes, launch_sizes)
    if problems:
        print("\nFALHAS na verificação:")
        for problem in problems:
            print("  -", problem)
        return 1

    print(f"\nOK: {len(ICON_ENTRIES)} ícones monocromáticos (RGB opaco, sem alpha) em {ICON_DIR}")
    print(f"OK: {len(LAUNCH_LOGOS)} LaunchLogos monocromáticos (RGB opaco, fundo #08090C) em {LAUNCH_DIR}")
    icon_1024 = ICON_DIR / "AppIcon-1024.png"
    print(f"AppIcon 1024: {icon_1024} ({icon_1024.stat().st_size} bytes)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
