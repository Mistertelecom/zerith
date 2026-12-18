#!/usr/bin/env python3
"""Copia o build web (apps/ios/web/dist) para o bundle do app (apps/ios/Zerith/Web).

- Valida que `dist/index.html` existe e não está vazio.
- Substitui a pasta `Zerith/Web` inteira (cópia limpa, sem sobras de builds antigos).
- Normaliza caminhos absolutos `/assets/...` em index.html e CSS para relativos
  (`./assets/...`), de modo que o bundle funcione via file:// no WKWebView mesmo
  se o Vite for configurado com base "/". O esperado é que o build já saia com
  `base: './'` (é o caso de apps/ios/web/vite.config.ts); isto é uma rede de
  segurança. Se sobrar caminho absoluto em JS, avisa (não quebra o build).
- Ao final, confere os arquivos essenciais e imprime um resumo.

Uso:
  python3 apps/ios/scripts/sync_web.py [--dist CAMINHO] [--dest CAMINHO] [--check]

Somente biblioteca padrão (roda no Windows, Linux e macOS).
"""
from __future__ import annotations

import argparse
import re
import shutil
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DEFAULT_DIST = ROOT / "web" / "dist"
DEFAULT_DEST = ROOT / "Zerith" / "Web"

# Atributos HTML com caminho absoluto na raiz (ignora "//cdn..." e URLs http).
HTML_ABS_ATTR = re.compile(r'(\b(?:src|href|poster|data-src)=["\'])/(?!/)')
# url(/assets/...) dentro de CSS localizado em assets/ → url(./...)
CSS_ABS_URL = re.compile(r'url\(\s*(["\']?)/assets/')
# Caminho absoluto de asset dentro de JS (só para aviso).
JS_ABS_ASSET = re.compile(r'["\'`]/assets/')


def human_size(num_bytes: int) -> str:
    value = float(num_bytes)
    for unit in ("B", "KiB", "MiB", "GiB"):
        if value < 1024.0 or unit == "GiB":
            return f"{value:.1f} {unit}" if unit != "B" else f"{int(value)} B"
        value /= 1024.0
    return f"{num_bytes} B"


def read_text(path: Path) -> str:
    return path.read_text(encoding="utf-8")


def write_text(path: Path, text: str) -> None:
    path.write_text(text, encoding="utf-8", newline="\n")


def main() -> int:
    parser = argparse.ArgumentParser(description="Copia apps/ios/web/dist para apps/ios/Zerith/Web")
    parser.add_argument("--dist", default=str(DEFAULT_DIST), help="pasta do build web (padrão: apps/ios/web/dist)")
    parser.add_argument("--dest", default=str(DEFAULT_DEST), help="destino no bundle (padrão: apps/ios/Zerith/Web)")
    parser.add_argument("--check", action="store_true", help="só verifica o destino atual; não copia")
    args = parser.parse_args()

    dist = Path(args.dist).resolve()
    dest = Path(args.dest).resolve()

    index = dest / "index.html"
    if args.check:
        if not index.is_file() or index.stat().st_size == 0:
            print(f"ERRO: bundle web ausente em {dest} (index.html não encontrado).", file=sys.stderr)
            return 1
        print(f"OK: bundle web presente em {dest} ({index.stat().st_size} bytes em index.html)")
        return 0

    if not dist.is_dir():
        print(
            "ERRO: build web não encontrado em "
            f"{dist}.\n"
            "Rode `npm ci && npm run build` em apps/ios/web (ou `npm install` se não houver lockfile) antes.",
            file=sys.stderr,
        )
        return 1

    src_index = dist / "index.html"
    if not src_index.is_file() or src_index.stat().st_size == 0:
        print(
            f"ERRO: {src_index} não existe ou está vazio. O build web (Vite) não gerou o bundle esperado.",
            file=sys.stderr,
        )
        return 1

    try:
        dest.relative_to(ROOT)
    except ValueError:
        # Destino fora do projeto é permitido, mas nunca apagamos algo que não
        # pareça ser a pasta Web do bundle (proteção contra --dest errado).
        pass
    if dest.name != "Web" or dest.parent.name != "Zerith":
        print(f"ERRO: destino inesperado '{dest}' (esperado .../Zerith/Web).", file=sys.stderr)
        return 1

    # Cópia limpa.
    if dest.exists():
        shutil.rmtree(dest)
    shutil.copytree(dist, dest, symlinks=False)

    rewrites_html = 0
    rewrites_css = 0
    js_warnings: list[str] = []

    # index.html: atributos absolutos → relativos.
    html_path = dest / "index.html"
    html_text = read_text(html_path)
    html_text, n = HTML_ABS_ATTR.subn(r"\1./", html_text)
    rewrites_html += n
    if "src=\"/src/" in html_text or "href=\"/src/" in html_text:
        print("AVISO: index.html referencia /src/... (build de desenvolvimento?).", file=sys.stderr)
    write_text(html_path, html_text)

    # CSS: url(/assets/x) → url(./x) (o CSS fica em assets/).
    for css_path in sorted(dest.rglob("*.css")):
        css_text = read_text(css_path)
        new_css, n = CSS_ABS_URL.subn(r"url(\1./", css_text)
        if n:
            write_text(css_path, new_css)
            rewrites_css += n

    # JS: apenas diagnóstico (não reescrevemos imports de módulo).
    for js_path in sorted(dest.rglob("*.js")):
        try:
            js_text = js_path.read_text(encoding="utf-8")
        except UnicodeDecodeError:
            continue
        if JS_ABS_ASSET.search(js_text):
            rel = js_path.relative_to(dest)
            js_warnings.append(str(rel))

    # Arquivos essenciais.
    missing: list[str] = []
    assets_dir = dest / "assets"
    if not assets_dir.is_dir():
        missing.append("assets/")
    js_assets = sorted(assets_dir.glob("*.js")) if assets_dir.is_dir() else []
    css_assets = sorted(assets_dir.glob("*.css")) if assets_dir.is_dir() else []
    if assets_dir.is_dir() and not js_assets:
        missing.append("assets/*.js")
    if missing:
        print("ERRO: bundle web incompleto; faltando: " + ", ".join(missing), file=sys.stderr)
        return 1

    files = [p for p in dest.rglob("*") if p.is_file()]
    total = sum(p.stat().st_size for p in files)

    print("Bundle web sincronizado:")
    print(f"  origem : {dist}")
    print(f"  destino: {dest}")
    print(f"  arquivos: {len(files)} ({human_size(total)})")
    print(f"  index.html: {html_path.stat().st_size} bytes; rewrites HTML={rewrites_html}, CSS={rewrites_css}")
    for js in js_assets:
        print(f"  js: assets/{js.name} ({human_size(js.stat().st_size)})")
    for css in css_assets:
        print(f"  css: assets/{css.name} ({human_size(css.stat().st_size)})")
    print("  index.html (head):")
    for line in html_text.splitlines()[:24]:
        print("    " + line.strip()[:160])
    if js_warnings:
        print(
            "AVISO: caminhos absolutos '/assets/' encontrados em JS: "
            + ", ".join(js_warnings)
            + ". O bundle pode falhar em file://; garanta `base: './'` no vite.config.",
            file=sys.stderr,
        )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
