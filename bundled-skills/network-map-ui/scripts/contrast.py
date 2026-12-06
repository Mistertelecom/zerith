"""WCAG 2 contrast ratio for color pairs.

    python contrast.py FG BG [FG BG ...] [--min 4.5]
    python contrast.py --self-test

Colors: #rgb, #rrggbb or oklch(L C H) (L 0-1, H in degrees). No alpha:
blend a translucent color over its background first. Exit 1 if a pair is
under --min.
"""

import math
import re
import sys


def _srgb_channel(v):
    return v / 12.92 if v <= 0.04045 else ((v + 0.055) / 1.055) ** 2.4


def linear_rgb(color):
    c = color.strip().lower()
    m = re.fullmatch(r"#?([0-9a-f]{3}|[0-9a-f]{6})", c)
    if m:
        h = m.group(1)
        if len(h) == 3:
            h = "".join(ch * 2 for ch in h)
        return [_srgb_channel(int(h[i:i + 2], 16) / 255) for i in (0, 2, 4)]
    m = re.fullmatch(r"oklch\(\s*([\d.]+)(%?)\s+([\d.]+)\s+([\d.]+)(?:deg)?\s*\)", c)
    if m:
        L = float(m.group(1)) / (100 if m.group(2) else 1)
        C, H = float(m.group(3)), math.radians(float(m.group(4)))
        a, b = C * math.cos(H), C * math.sin(H)
        l = (L + 0.3963377774 * a + 0.2158037573 * b) ** 3
        mm = (L - 0.1055613458 * a - 0.0638541728 * b) ** 3
        s = (L - 0.0894841775 * a - 1.2914855480 * b) ** 3
        rgb = [
            4.0767416621 * l - 3.3077115913 * mm + 0.2309699292 * s,
            -1.2684380046 * l + 2.6097574011 * mm - 0.3413193965 * s,
            -0.0041960863 * l - 0.7034186147 * mm + 1.7076147010 * s,
        ]
        return [min(1.0, max(0.0, v)) for v in rgb]
    raise ValueError(f"cor não reconhecida: {color!r} (use #hex ou oklch(L C H))")


def ratio(fg, bg):
    lum = [0.2126 * r + 0.7152 * g + 0.0722 * b for r, g, b in (linear_rgb(fg), linear_rgb(bg))]
    hi, lo = max(lum), min(lum)
    return (hi + 0.05) / (lo + 0.05)


def _self_test():
    assert round(ratio("#fff", "#000"), 1) == 21.0
    assert round(ratio("#777", "#fff"), 2) == 4.48
    assert round(ratio("oklch(1 0 0)", "#000"), 1) == 21.0
    assert ratio("#e02020", "#e02020") == 1.0
    print("ok")


def main(argv):
    if argv == ["--self-test"]:
        _self_test()
        return 0
    minimum = 4.5
    if "--min" in argv:
        i = argv.index("--min")
        minimum = float(argv[i + 1])
        argv = argv[:i] + argv[i + 2:]
    if not argv or len(argv) % 2:
        print(__doc__)
        return 2
    failed = 0
    for fg, bg in zip(argv[::2], argv[1::2]):
        r = ratio(fg, bg)
        ok = r >= minimum
        failed += not ok
        print(f"{r:5.2f}:1  {'ok    ' if ok else 'FALHOU'}  {fg} sobre {bg}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
