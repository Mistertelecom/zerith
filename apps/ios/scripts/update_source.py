#!/usr/bin/env python3
"""Atualiza apps/ios/source.json (formato AltStore/ESign/SideStore/Feather)."""

from __future__ import annotations

import argparse
import datetime as dt
import json
from pathlib import Path

DEFAULT_SOURCE = Path(__file__).resolve().parent.parent / "source.json"
BUNDLE_ID = "com.zerith.mobile"


def main() -> int:
    parser = argparse.ArgumentParser(description="Atualiza a fonte JSON do ESign/AltStore do Zerith iOS.")
    parser.add_argument("--source", type=Path, default=DEFAULT_SOURCE, help="Caminho para source.json")
    parser.add_argument("--version", required=True, help="Versão do app iOS (ex.: 0.3.0)")
    parser.add_argument("--build", required=True, help="Número de build CFBundleVersion (ex.: 4)")
    parser.add_argument("--download-url", required=True, help="URL direta de download do .ipa")
    parser.add_argument("--size", type=int, required=True, help="Tamanho do .ipa em bytes")
    parser.add_argument("--notes", required=True, help="Resumo das novidades desta versão")
    parser.add_argument(
        "--date",
        default=dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%d"),
        help="Data ISO YYYY-MM-DD (padrão: hoje UTC)",
    )
    parser.add_argument("--min-os", default="16.0", help="Versão mínima do iOS (padrão: 16.0)")
    args = parser.parse_args()

    data = json.loads(args.source.read_text(encoding="utf-8"))
    apps = data.get("apps")
    if not isinstance(apps, list) or not apps:
        raise SystemExit(f"ERRO: campo 'apps' ausente ou vazio em {args.source}")

    target = next((a for a in apps if a.get("bundleIdentifier") == BUNDLE_ID), None)
    if target is None:
        raise SystemExit(f"ERRO: bundleIdentifier '{BUNDLE_ID}' não encontrado em {args.source}")

    entry = {
        "version": args.version,
        "buildVersion": str(args.build),
        "date": args.date,
        "localizedDescription": args.notes,
        "downloadURL": args.download_url,
        "size": args.size,
        "minOSVersion": args.min_os,
    }

    existing_versions = target.get("versions") if isinstance(target.get("versions"), list) else []
    deduped = [v for v in existing_versions if v.get("version") != args.version]
    target["versions"] = [entry, *deduped]
    target["version"] = args.version
    target["versionDate"] = args.date
    target["versionDescription"] = args.notes
    target["downloadURL"] = args.download_url
    target["size"] = args.size

    args.source.write_text(json.dumps(data, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(f"OK: {args.source} atualizado para v{args.version} (build {args.build})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
