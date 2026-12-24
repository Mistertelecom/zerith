"""Vendor symbols for Python desktop apps. Copy this file and assets/vendors/
into the project, side by side (vendor_marks.py + vendors/).

    svg = vendor_svg("CCR1036", dark=True)          # PyQt/PySide: QSvgRenderer(svg.encode())
    img = tk_symbol("huawei_olt", 24, dark=True)    # Tk 9+: Label(image=img); keep a reference
    vendor("AN5516")  -> {"id": "fiberhome", "name": "FiberHome", ...}

None means an unknown vendor, or a Tk without SVG (8.6): show the first two
letters of the name, or the icon of the device type.
"""
import json
import re
from pathlib import Path

DIR = Path(__file__).resolve().parent / "vendors"
if not DIR.is_dir():
    DIR = Path(__file__).resolve().parent.parent / "assets" / "vendors"
VENDORS = json.loads((DIR / "vendors.json").read_text(encoding="utf-8"))


def vendor(*hints):
    for hint in hints:
        text = re.sub(r"[_\-./()]+", " ", str(hint or "")).strip()
        for v in VENDORS if text else ():
            if v["id"] == text.lower() or re.search(v["match"], text, re.I):
                return v
    return None


def vendor_svg(hint, dark=False):
    v = vendor(hint)
    if not v or "initials" in v:
        return None
    svg = (DIR / f"{v['id']}.svg").read_text(encoding="utf-8")
    if v.get("ownColors"):
        return svg
    color = v["dark" if dark else "light"]
    head, body = re.match(r"([\s\S]*?<svg[^>]*>)([\s\S]*)", svg).groups()
    head = re.sub(r'\sfill="[^"]*"', "", head).replace("<svg ", f'<svg fill="{color}" ', 1)
    if v.get("flat"):
        body = re.sub(r'\sfill="#\w+"', "", body)
    return head + body.replace("currentColor", color)


def tk_symbol(hint, size=24, dark=False):
    import tkinter as tk
    svg = vendor_svg(hint, dark)
    try:
        return svg and tk.PhotoImage(data=svg, format=f"svg -scaletoheight {size}")
    except tk.TclError:  # Tk 8.6 has no SVG
        return None
