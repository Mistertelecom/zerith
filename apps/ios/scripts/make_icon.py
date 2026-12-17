#!/usr/bin/env python3
"""Gera o ícone do app Zerith, o logo do launch screen e os Contents.json.

Saída (versionada no repositório):
  apps/ios/Zerith/Assets.xcassets/AppIcon.appiconset/   PNGs opacos (RGB, sem alpha)
  apps/ios/Zerith/Assets.xcassets/LaunchLogo.imageset/  PNGs RGBA (transparentes)

Dependências: Pillow + numpy. Neste workspace o Python com ambas é o runtime
empacotado (veja `load_workspace_dependencies`); exemplo:
  C:/Users/JOAO/.dsh/dsh-runtimes/dsh-primary-runtime/dependencies/python/python.exe \
      apps/ios/scripts/make_icon.py

O desenho é feito em coordenadas de 1024 unidades e renderizado com
supersampling (2x para 1024 px; 4x para os demais tamanhos) e reduzido com
LANCZOS. A arte é 100% vetorial/gerada aqui — sem fontes externas.

Marca: fundo obsidiana (#08090C) com brilho azul-safira, um "tile" de vidro
safira arredondado, o Z do símbolo oficial (logo-white.svg: M10 10.5h12L10 21.5h12,
traço 2.6, pontas arredondadas) em branco luminoso e uma órbita fina com um
corpo satélite. O AppIcon é FULL-BLEED e opaco (a App Store rejeita alpha).
"""
from __future__ import annotations

import json
import math
import sys
from pathlib import Path

try:
    import numpy as np
    from PIL import Image, ImageDraw, ImageFilter
except Exception as exc:  # pragma: no cover - mensagem amigável
    print("ERRO: este script precisa de Pillow e numpy. Detalhe:", exc, file=sys.stderr)
    raise SystemExit(1)

ROOT = Path(__file__).resolve().parent.parent
ASSETS = ROOT / "Zerith" / "Assets.xcassets"
ICON_DIR = ASSETS / "AppIcon.appiconset"
LAUNCH_DIR = ASSETS / "LaunchLogo.imageset"

OBSIDIAN = (8, 9, 12)
WHITE = (255, 255, 255)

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
# Utilidades de desenho
# --------------------------------------------------------------------------- #

def _smoothstep(t):
    t = np.clip(t, 0.0, 1.0)
    return t * t * (3.0 - 2.0 * t)


def _unit_grid(width: int):
    """Coordenadas de pixel no espaço de 1024 unidades (float32)."""
    f = width / 1024.0
    yy, xx = np.mgrid[0:width, 0:width].astype(np.float32)
    return (xx + 0.5) / f, (yy + 0.5) / f


def glow_from_alpha(width: int, alpha: Image.Image, color, radius: float, strength: float = 1.0) -> Image.Image:
    """Camada RGBA de brilho: alpha borrado com uma cor sólida."""
    if radius > 0:
        alpha = alpha.filter(ImageFilter.GaussianBlur(radius=radius))
    lut = [min(255, int(i * strength)) for i in range(256)]
    layer = Image.new("RGBA", (width, width), (color[0], color[1], color[2], 0))
    layer.putalpha(alpha.point(lut))
    return layer


def rounded_mask(width: int, unit: float, x0: float, y0: float, x1: float, y1: float, radius: float) -> Image.Image:
    f = width / unit
    mask = Image.new("L", (width, width), 0)
    ImageDraw.Draw(mask).rounded_rectangle(
        [round(x0 * f), round(y0 * f), round(x1 * f), round(y1 * f)],
        radius=round(radius * f),
        fill=255,
    )
    return mask


def make_background(width: int) -> np.ndarray:
    """Fundo full-bleed: obsidiana + brilho safira + leve diagonal + vinheta + grão."""
    x, y = _unit_grid(width)
    u = x / 1024.0
    v = y / 1024.0

    base = np.array([6.5, 7.5, 10.5], dtype=np.float32)
    sapphire = np.array([26.0, 56.0, 136.0], dtype=np.float32)

    # Brilho radial atrás do tile (centro um pouco abaixo do centro geométrico).
    r1 = np.sqrt((u - 0.5) ** 2 + (v - 0.54) ** 2)
    g1 = np.clip(1.0 - r1 / 0.64, 0.0, 1.0) ** 2.05
    col = base[None, None, :] + g1[..., None] * (sapphire - base)[None, None, :]

    # Sheen diagonal frio (canto inferior direito mais azul).
    diag = np.clip((u * 0.58 + v * 0.42 - 0.36) / 0.64, 0.0, 1.0) ** 1.7
    col = col + diag[..., None] * np.array([7.0, 15.0, 38.0], dtype=np.float32)[None, None, :]

    # Segundo acento no canto inferior direito.
    r2 = np.sqrt((u - 0.94) ** 2 + (v - 0.96) ** 2)
    g2 = np.clip(1.0 - r2 / 0.56, 0.0, 1.0) ** 2.5
    col = col + g2[..., None] * np.array([8.0, 21.0, 64.0], dtype=np.float32)[None, None, :]

    # Vinheta suave nos cantos.
    vr = np.sqrt((u - 0.5) ** 2 + (v - 0.5) ** 2) / 0.7071
    vig = 1.0 - 0.42 * np.clip(vr, 0.0, 1.0) ** 2.5
    col = col * vig[..., None]

    # Micro-grão para evitar banding no gradiente.
    rng = np.random.default_rng(20261217)
    col = col + rng.normal(0.0, 0.85, size=(width, width, 1)).astype(np.float32)

    return np.clip(col, 0.0, 255.0).astype(np.uint8)


def make_tile_gradient(width: int, unit: float, x0: float, y0: float, x1: float, y1: float) -> np.ndarray:
    """Gradiente interno do tile de vidro safira (azul profundo → quase preto)."""
    f = width / unit
    yy, xx = np.mgrid[0:width, 0:width].astype(np.float32)
    ux = ((xx + 0.5) - x0 * f) / ((x1 - x0) * f)
    vy = ((yy + 0.5) - y0 * f) / ((y1 - y0) * f)

    g = _smoothstep(0.58 * ux + 0.42 * vy)
    top = np.array([25.0, 47.0, 103.0], dtype=np.float32)
    bottom = np.array([8.0, 12.5, 28.0], dtype=np.float32)
    col = top[None, None, :] + (bottom - top)[None, None, :] * g[..., None]

    # Luz interna superior-esquerda (vidro).
    hr = np.sqrt((ux - 0.30) ** 2 + (vy - 0.24) ** 2)
    hg = np.clip(1.0 - hr / 0.95, 0.0, 1.0) ** 2.1
    col = col + hg[..., None] * np.array([24.0, 48.0, 116.0], dtype=np.float32)[None, None, :]

    # Reflexo azul discreto no canto inferior direito.
    lr = np.sqrt((ux - 0.86) ** 2 + (vy - 0.92) ** 2)
    lg = np.clip(1.0 - lr / 0.78, 0.0, 1.0) ** 2.6
    col = col + lg[..., None] * np.array([6.0, 15.0, 48.0], dtype=np.float32)[None, None, :]

    return np.clip(col, 0.0, 255.0).astype(np.uint8)


def make_z_gradient(width: int, unit: float, y_top: float, y_bottom: float) -> np.ndarray:
    """Branco luminoso no topo → azul-gelo suave na base (preenchimento do Z)."""
    f = width / unit
    yy, _ = np.mgrid[0:width, 0:width].astype(np.float32)
    t = np.clip(((yy + 0.5) / f - y_top) / (y_bottom - y_top), 0.0, 1.0)
    t = _smoothstep(t)
    top = np.array([255.0, 255.0, 255.0], dtype=np.float32)
    bottom = np.array([214.0, 229.0, 255.0], dtype=np.float32)
    col = top[None, None, :] + (bottom - top)[None, None, :] * t[..., None]
    return np.clip(col, 0.0, 255.0).astype(np.uint8)


def z_mask(width: int, unit: float, x1: float, y1: float, x2: float, y2: float, stroke: float) -> Image.Image:
    """Máscara do Z da marca: M x1,y1 h(x2-x1) L x1,y2 h(x2-x1), traço com pontas/junções redondas."""
    f = width / unit
    mask = Image.new("L", (width, width), 0)
    draw = ImageDraw.Draw(mask)
    pts = [(x1 * f, y1 * f), (x2 * f, y1 * f), (x1 * f, y2 * f), (x2 * f, y2 * f)]
    w = max(1, int(round(stroke * f)))
    draw.line(pts, fill=255, width=w, joint="curve")
    r = w / 2.0
    for px, py in pts:
        draw.ellipse([px - r, py - r, px + r, py + r], fill=255)
    return mask


def _orbit_point(t_deg: float, center=(512.0, 512.0), rx=462.0, ry=148.0, tilt_deg=-22.0):
    t = math.radians(t_deg)
    tilt = math.radians(tilt_deg)
    lx = rx * math.cos(t)
    ly = ry * math.sin(t)
    return (
        center[0] + lx * math.cos(tilt) - ly * math.sin(tilt),
        center[1] + lx * math.sin(tilt) + ly * math.cos(tilt),
    )


# --------------------------------------------------------------------------- #
# App icon (1024 unidades, full-bleed, opaco)
# --------------------------------------------------------------------------- #

def render_app_icon(size: int) -> Image.Image:
    ss = 4 if size <= 180 else 2
    width = size * ss
    f = width / 1024.0

    # 1) Fundo obsidiana/safira.
    img = Image.fromarray(make_background(width)).convert("RGBA")

    # 2) Órbita (atrás do tile, aparece saindo pelos cantos).
    orbit = Image.new("RGBA", (width, width), (0, 0, 0, 0))
    od = ImageDraw.Draw(orbit)

    ring_pts = [(x * f, y * f) for x, y in (_orbit_point(t) for t in range(0, 361, 3))]
    od.line(ring_pts, fill=(118, 158, 255, 150), width=max(1, round(4.4 * f)), joint="curve")

    echo = [(_orbit_point(t, rx=500.0, ry=176.0, tilt_deg=-22.0)) for t in range(0, 361, 4)]
    echo_pts = [(x * f, y * f) for x, y in echo]
    od.line(echo_pts, fill=(96, 134, 232, 62), width=max(1, round(2.6 * f)), joint="curve")

    # Arco mais brilhante no trecho superior direito da órbita.
    arc_pts = [(x * f, y * f) for x, y in (_orbit_point(t) for t in range(-64, 17, 2))]
    od.line(arc_pts, fill=(208, 226, 255, 242), width=max(1, round(6.6 * f)), joint="curve")
    for t_end in (-64.0, 16.0):
        ex, ey = _orbit_point(t_end)
        ex, ey = ex * f, ey * f
        rr = 3.4 * f
        od.ellipse([ex - rr, ey - rr, ex + rr, ey + rr], fill=(208, 226, 255, 242))

    # Corpo em órbita (satélite) com halo.
    bx, by = _orbit_point(-40.0)
    bx, by = bx * f, by * f
    halo = Image.new("RGBA", (width, width), (0, 0, 0, 0))
    hd = ImageDraw.Draw(halo)
    hr = 23.0 * f
    hd.ellipse([bx - hr, by - hr, bx + hr, by + hr], fill=(94, 146, 255, 225))
    halo = halo.filter(ImageFilter.GaussianBlur(radius=12.0 * f))
    img.alpha_composite(halo)

    od.ellipse([bx - 7.6 * f, by - 7.6 * f, bx + 7.6 * f, by + 7.6 * f], fill=(242, 247, 255, 255))

    img.alpha_composite(glow_from_alpha(width, orbit.getchannel("A"), (86, 136, 255), radius=17.0 * f, strength=0.62))
    img.alpha_composite(orbit)

    # 3) Tile de vidro safira (sombra + halo + preenchimento + borda).
    tile = (156.0, 156.0, 868.0, 868.0, 232.0)
    tile_mask = rounded_mask(width, 1024.0, *tile)

    shadow_mask = rounded_mask(width, 1024.0, 156.0, 190.0, 868.0, 902.0, 232.0)
    img.alpha_composite(glow_from_alpha(width, shadow_mask, (0, 0, 0), radius=46.0 * f, strength=0.66))
    img.alpha_composite(glow_from_alpha(width, tile_mask, (58, 110, 255), radius=58.0 * f, strength=0.44))

    tile_rgb = make_tile_gradient(width, 1024.0, *tile[:4])
    tile_layer = Image.fromarray(tile_rgb).convert("RGBA")
    tile_layer.putalpha(tile_mask)
    img.alpha_composite(tile_layer)

    border = Image.new("RGBA", (width, width), (0, 0, 0, 0))
    ImageDraw.Draw(border).rounded_rectangle(
        [round(156 * f), round(156 * f), round(868 * f), round(868 * f)],
        radius=round(232 * f),
        outline=(176, 202, 255, 96),
        width=max(1, round(3.0 * f)),
    )
    img.alpha_composite(border)

    # 4) Z branco luminoso com glow safira.
    z = z_mask(width, 1024.0, 332.0, 347.0, 692.0, 677.0, 86.0)
    img.alpha_composite(glow_from_alpha(width, z, (74, 128, 255), radius=40.0 * f, strength=0.82))
    img.alpha_composite(glow_from_alpha(width, z, (150, 190, 255), radius=12.0 * f, strength=0.55))

    z_rgb = make_z_gradient(width, 1024.0, 304.0, 720.0)
    z_layer = Image.fromarray(z_rgb).convert("RGBA")
    z_layer.putalpha(z)
    img.alpha_composite(z_layer)

    # 5) Reduz com LANCZOS e garante RGB opaco (sem canal alpha).
    return img.convert("RGB").resize((size, size), Image.Resampling.LANCZOS)


# --------------------------------------------------------------------------- #
# LaunchLogo (220 unidades, RGBA transparente, mesma linguagem visual)
# --------------------------------------------------------------------------- #

def render_launch_logo(size: int) -> Image.Image:
    unit = 220.0
    ss = 4
    width = size * ss
    f = width / unit

    img = Image.new("RGBA", (width, width), (0, 0, 0, 0))

    tile = (26.0, 26.0, 194.0, 194.0, 50.0)
    tile_mask = rounded_mask(width, unit, *tile)

    # Sombra curta + halo safira (borrões cabem na margem transparente).
    shadow_mask = rounded_mask(width, unit, 26.0, 30.0, 194.0, 198.0, 50.0)
    img.alpha_composite(glow_from_alpha(width, shadow_mask, (0, 0, 0), radius=4.0 * f, strength=0.55))
    img.alpha_composite(glow_from_alpha(width, tile_mask, (62, 116, 255), radius=6.4 * f, strength=0.62))
    img.alpha_composite(glow_from_alpha(width, tile_mask, (126, 168, 255), radius=2.2 * f, strength=0.36))

    tile_rgb = make_tile_gradient(width, unit, *tile[:4])
    tile_layer = Image.fromarray(tile_rgb).convert("RGBA")
    tile_layer.putalpha(tile_mask)
    img.alpha_composite(tile_layer)

    border = Image.new("RGBA", (width, width), (0, 0, 0, 0))
    ImageDraw.Draw(border).rounded_rectangle(
        [round(26 * f), round(26 * f), round(194 * f), round(194 * f)],
        radius=round(50 * f),
        outline=(182, 206, 255, 110),
        width=max(1, round(1.0 * f)),
    )
    img.alpha_composite(border)

    # Z (mesmo traço da marca, proporcional ao tile).
    z = z_mask(width, unit, 66.0, 72.0, 154.0, 148.0, 20.0)
    img.alpha_composite(glow_from_alpha(width, z, (80, 134, 255), radius=9.5 * f, strength=0.82))
    img.alpha_composite(glow_from_alpha(width, z, (160, 196, 255), radius=3.0 * f, strength=0.55))

    z_rgb = make_z_gradient(width, unit, 62.0, 158.0)
    z_layer = Image.fromarray(z_rgb).convert("RGBA")
    z_layer.putalpha(z)
    img.alpha_composite(z_layer)

    # Poeira orbital: dois pontinhos de luz fora do tile.
    dust = Image.new("RGBA", (width, width), (0, 0, 0, 0))
    dd = ImageDraw.Draw(dust)
    for dx, dy, r in [(196.0, 34.0, 2.2), (24.0, 188.0, 1.4)]:
        dd.ellipse([(dx - r) * f, (dy - r) * f, (dx + r) * f, (dy + r) * f], fill=(220, 234, 255, 240))
    img.alpha_composite(glow_from_alpha(width, dust.getchannel("A"), (112, 158, 255), radius=2.8 * f, strength=0.85))
    img.alpha_composite(dust)

    return img.resize((size, size), Image.Resampling.LANCZOS)


# --------------------------------------------------------------------------- #
# Verificação
# --------------------------------------------------------------------------- #

def verify(icon_sizes: dict[str, int], launch_sizes: dict[str, int]) -> list[str]:
    problems: list[str] = []

    for _, _, _, filename in ICON_ENTRIES:
        path = ICON_DIR / filename
        expected = icon_sizes[filename]
        if not path.exists():
            problems.append(f"ícone ausente: {filename}")
            continue
        with Image.open(path) as im:
            if im.size != (expected, expected):
                problems.append(f"{filename}: tamanho {im.size} != {(expected, expected)}")
            if im.mode != "RGB":
                problems.append(f"{filename}: modo {im.mode} (esperado RGB opaco, sem alpha)")
            if im.format != "PNG":
                problems.append(f"{filename}: formato {im.format} (esperado PNG)")

    for _, filename, expected in LAUNCH_LOGOS:
        path = LAUNCH_DIR / filename
        if not path.exists():
            problems.append(f"launch logo ausente: {filename}")
            continue
        with Image.open(path) as im:
            if im.size != (expected, expected):
                problems.append(f"{filename}: tamanho {im.size} != {(expected, expected)}")
            if im.mode != "RGBA":
                problems.append(f"{filename}: modo {im.mode} (esperado RGBA)")
            alpha = im.getchannel("A")
            if alpha.getpixel((0, 0)) != 0 or alpha.getpixel((expected - 1, expected - 1)) != 0:
                problems.append(f"{filename}: cantos deveriam ser transparentes")
            if alpha.getextrema()[1] < 250:
                problems.append(f"{filename}: nenhum pixel opaco encontrado")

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

    print(f"\nOK: {len(ICON_ENTRIES)} ícones (RGB opaco, sem alpha) em {ICON_DIR}")
    print(f"OK: {len(LAUNCH_LOGOS)} LaunchLogos (RGBA) em {LAUNCH_DIR}")
    icon_1024 = ICON_DIR / "AppIcon-1024.png"
    print(f"AppIcon 1024: {icon_1024} ({icon_1024.stat().st_size} bytes)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
