#!/usr/bin/env python3
"""Escolhe um iPhone disponível no Simulador iOS e imprime o UDID.

Entrada: JSON de `xcrun simctl list devices available -j` (stdin ou arquivo).
Saída:   UDID na stdout; nome/runtime na stderr (para log).

Critério: prefere o runtime iOS mais novo que tenha iPhone; dentro dele, prefere
modelos "padrão" (não Plus/Pro Max) em ordem de preferência, com fallback para
qualquer iPhone. Nunca escolhe iPad/Watch/Apple TV. Sai com código 1 se não
houver nenhum iPhone disponível.

Uso:
  xcrun simctl list devices available -j | python3 apps/ios/scripts/select_simulator.py
"""
from __future__ import annotations

import json
import re
import sys

# Modelos preferidos (telas 6.1"/6.3", boas para screenshots de app).
PREFERRED = [
    "iPhone 16 Pro",
    "iPhone 16",
    "iPhone 17 Pro",
    "iPhone 17",
    "iPhone 15 Pro",
    "iPhone 15",
    "iPhone 16e",
    "iPhone 17e",
    "iPhone 16 Plus",
    "iPhone 15 Plus",
    "iPhone 14 Pro",
    "iPhone 14",
    "iPhone 13",
    "iPhone SE (3rd generation)",
    "iPhone SE (2nd generation)",
]


def runtime_version(runtime_key: str) -> tuple[int, ...]:
    """'com.apple.CoreSimulator.SimRuntime.iOS-18-5' → (18, 5)."""
    match = re.search(r"iOS-(\d+)(?:-(\d+))?(?:-(\d+))?", runtime_key)
    if not match:
        return (0,)
    return tuple(int(part) for part in match.groups() if part is not None)


def is_plain_iphone(name: str) -> bool:
    if not name.startswith("iPhone"):
        return False
    lowered = name.lower()
    if "clone" in lowered or "twin" in lowered:
        return False
    return "plus" not in lowered and "pro max" not in lowered


def main() -> int:
    if len(sys.argv) > 1:
        with open(sys.argv[1], "r", encoding="utf-8") as handle:
            data = json.load(handle)
    else:
        data = json.load(sys.stdin)

    devices_by_runtime: dict[str, list[dict]] = data.get("devices", {})
    candidates: list[tuple[tuple[int, ...], int, str, dict, str]] = []

    for runtime_key, devices in devices_by_runtime.items():
        if ".iOS-" not in runtime_key:
            continue
        version = runtime_version(runtime_key)
        for index, device in enumerate(devices):
            if not isinstance(device, dict):
                continue
            if device.get("isAvailable") is False:
                continue
            name = str(device.get("name", ""))
            udid = str(device.get("udid", ""))
            if not name.startswith("iPhone") or not udid:
                continue
            if "clone" in name.lower() or "twin" in name.lower():
                continue
            if name in PREFERRED:
                pref = PREFERRED.index(name)
            elif is_plain_iphone(name):
                pref = len(PREFERRED) + 1
            else:
                pref = len(PREFERRED) + 2
            candidates.append((version, -pref, name, device, runtime_key))

    if not candidates:
        print("ERRO: nenhum iPhone disponível no simulador (xcrun simctl list devices available -j).", file=sys.stderr)
        return 1

    # Maior versão de iOS; depois melhor preferência (neg_pref maior = índice menor);
    # depois nome. `reverse=True` faz a ordenação decrescente da tupla inteira.
    candidates.sort(key=lambda item: (item[0], item[1], item[2]), reverse=True)
    _version, _neg_pref, name, device, runtime_key = candidates[0]
    runtime_name = runtime_key.split(".")[-1]
    print(f"Simulador: {name} — {runtime_name} — UDID {device['udid']} (estado: {device.get('state', '?')})", file=sys.stderr)
    print(device["udid"])
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
