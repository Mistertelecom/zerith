#!/usr/bin/env bash
# Captura screenshots reais do app Zerith no Simulador iOS (requer macOS + Xcode).
#
# Uso:
#   bash apps/ios/scripts/capture_screenshots.sh <caminho/Zerith.app> [dir-saida] [bundle-id]
#
# Gera (dir-saida padrão: docs/screenshots/ios):
#   01-onboarding.png  — instalação limpa, launch com `--fresh` (força onboarding
#                        mesmo que o Keychain do simulador tenha token antigo)
#   02-demo-home.png   — launch com `--demo` → shell carrega Web/index.html?demo=1
#   03-deep-link.png   — opcional (ZERITH_CAPTURE_DEEPLINK=1): abre zerith://pair?d=...
#                        com o app já rodando, provando a entrega do deep link.
#
# Env:
#   ZERITH_WAIT_ONBOARDING=10  segundos de espera antes do screenshot de onboarding
#   ZERITH_WAIT_DEMO=10        segundos de espera antes do screenshot do demo
#   ZERITH_CAPTURE_DEEPLINK=0  1 = tenta capturar também o deep link
#   ZERITH_KEEP_SIM=0          1 = não faz shutdown do simulador ao final
#
# Compatível com bash 3.2. Sai com código != 0 se não houver iPhone/simulador
# ou se uma etapa essencial falhar; o workflow marca a etapa como
# continue-on-error para não derrubar o job do IPA.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
APP_PATH="${1:-}"
OUT_DIR="${2:-docs/screenshots/ios}"
BUNDLE_ID="${3:-com.zerith.mobile}"
WAIT_ONBOARDING="${ZERITH_WAIT_ONBOARDING:-10}"
WAIT_DEMO="${ZERITH_WAIT_DEMO:-10}"
CAPTURE_DEEPLINK="${ZERITH_CAPTURE_DEEPLINK:-0}"
KEEP_SIM="${ZERITH_KEEP_SIM:-0}"

fail() { echo "ERRO: $*" >&2; exit 1; }

[ -n "$APP_PATH" ] || fail "informe o caminho do Zerith.app. Uso: capture_screenshots.sh <Zerith.app> [dir-saida] [bundle-id]"
[ -d "$APP_PATH" ] || fail "Zerith.app não encontrado em '$APP_PATH'."
command -v xcrun >/dev/null 2>&1 || fail "xcrun não encontrado (este script roda apenas em macOS com Xcode)."
APP_PATH="$(cd "$(dirname "$APP_PATH")" && pwd)/$(basename "$APP_PATH")"

mkdir -p "$OUT_DIR"
OUT_DIR="$(cd "$OUT_DIR" && pwd)"

echo "== Escolhendo simulador iPhone disponível =="
SIM_LIST="$(xcrun simctl list devices available -j)"
UDID="$(printf '%s' "$SIM_LIST" | python3 "$SCRIPT_DIR/select_simulator.py")" || fail "nenhum iPhone disponível no simulador."
[ -n "$UDID" ] || fail "não foi possível escolher um simulador iPhone."

cleanup() {
  xcrun simctl terminate "$UDID" "$BUNDLE_ID" >/dev/null 2>&1 || true
  xcrun simctl status_bar "$UDID" clear >/dev/null 2>&1 || true
  if [ "$KEEP_SIM" != "1" ]; then
    xcrun simctl shutdown "$UDID" >/dev/null 2>&1 || true
  fi
}
trap cleanup EXIT

echo "== Preparando simulador $UDID =="
xcrun simctl boot "$UDID" >/dev/null 2>&1 || true
xcrun simctl bootstatus "$UDID" -b
xcrun simctl ui "$UDID" appearance dark >/dev/null 2>&1 || true
# Status bar "9:41" com bateria cheia, como nos screenshots da Apple.
xcrun simctl status_bar "$UDID" override \
  --time "9:41" \
  --dataNetwork wifi --wifiMode active --wifiBars 3 \
  --cellularMode active --cellularBars 4 \
  --batteryState charged --batteryLevel 100 >/dev/null 2>&1 || true

# Instalação limpa (remove dados do app; o Keychain do simulador pode persistir,
# mas o modo demo não grava credenciais e o onboarding normal não pareia).
xcrun simctl terminate "$UDID" "$BUNDLE_ID" >/dev/null 2>&1 || true
xcrun simctl uninstall "$UDID" "$BUNDLE_ID" >/dev/null 2>&1 || true
xcrun simctl install "$UDID" "$APP_PATH"
echo "App instalado: $APP_PATH"

shot() {
  # $1 = nome do arquivo, $2 = segundos de espera
  local name="$1"
  local wait_seconds="$2"
  sleep "$wait_seconds"
  xcrun simctl io "$UDID" screenshot "$OUT_DIR/$name"
  echo "Screenshot salvo: $OUT_DIR/$name"
}

echo "== 1/3 Onboarding (launch normal, instalação limpa) =="
xcrun simctl launch "$UDID" "$BUNDLE_ID" --fresh >/dev/null
shot "01-onboarding.png" "$WAIT_ONBOARDING"

echo "== 2/3 Demo/home (launch com --demo → Web/index.html?demo=1) =="
xcrun simctl terminate "$UDID" "$BUNDLE_ID" >/dev/null 2>&1 || true
sleep 1
xcrun simctl launch "$UDID" "$BUNDLE_ID" --demo >/dev/null
shot "02-demo-home.png" "$WAIT_DEMO"

if [ "$CAPTURE_DEEPLINK" = "1" ]; then
  echo "== 3/3 Deep link zerith://pair?d=... (best-effort) =="
  # Payload de exemplo (gateway fictício) só para provar que a URL chega ao app.
  DEEPLINK="$(python3 - <<'PY'
import base64, json
payload = {"v": 1, "url": "https://gateway.zerith.example", "code": "ABCD-EFGH"}
raw = json.dumps(payload, separators=(",", ":")).encode("utf-8")
print("zerith://pair?d=" + base64.urlsafe_b64encode(raw).decode("ascii").rstrip("="))
PY
)"
  echo "Abrindo: $DEEPLINK"
  xcrun simctl terminate "$UDID" "$BUNDLE_ID" >/dev/null 2>&1 || true
  sleep 1
  xcrun simctl launch "$UDID" "$BUNDLE_ID" >/dev/null
  sleep 7
  xcrun simctl openurl "$UDID" "$DEEPLINK"
  sleep 4
  xcrun simctl io "$UDID" screenshot "$OUT_DIR/03-deep-link.png"
  echo "Screenshot salvo: $OUT_DIR/03-deep-link.png"
fi

echo "== Screenshots capturados =="
ls -la "$OUT_DIR"
