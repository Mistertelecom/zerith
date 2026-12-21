#!/usr/bin/env bash
# Valida o Zerith.app compilado (iphoneos, Release) e empacota um IPA NÃO ASSINADO.
#
# Uso:
#   bash apps/ios/scripts/package_ipa.sh <caminho/Zerith.app> [saida.ipa]
#
# Env:
#   EXPECTED_BUNDLE_ID  bundle id esperado (padrão: com.zerith.mobile)
#
# O script FALHA (exit 1) se algo essencial estiver errado: Info.plist inválido,
# bundle id divergente, executável ausente/não-arm64, bundle web não embutido,
# ATS inseguro, câmera sem descrição de uso, URL scheme zerith ausente etc.
# Requer macOS (plutil, PlistBuddy, lipo, file, zip, shasum). Compatível com
# o bash 3.2 do macOS.
set -euo pipefail

APP_PATH="${1:-}"
OUT_IPA="${2:-dist/Zerith-unsigned.ipa}"
EXPECTED_BUNDLE_ID="${EXPECTED_BUNDLE_ID:-com.zerith.mobile}"

fail() {
  echo "ERRO: $*" >&2
  exit 1
}

[ -n "$APP_PATH" ] || fail "informe o caminho do Zerith.app. Uso: package_ipa.sh <Zerith.app> [saida.ipa]"
[ -d "$APP_PATH" ] || fail "Zerith.app não encontrado em '$APP_PATH'."
APP_PATH="$(cd "$(dirname "$APP_PATH")" && pwd)/$(basename "$APP_PATH")"

INFO_PLIST="$APP_PATH/Info.plist"
[ -f "$INFO_PLIST" ] || fail "Info.plist ausente em $APP_PATH."
plutil -lint "$INFO_PLIST" >/dev/null || fail "Info.plist inválido em $APP_PATH."

plist_value() {
  /usr/libexec/PlistBuddy -c "Print :$1" "$INFO_PLIST" 2>/dev/null || true
}

# ── Identidade ──────────────────────────────────────────────────────────────
BUNDLE_ID="$(plist_value CFBundleIdentifier)"
DISPLAY_NAME="$(plist_value CFBundleDisplayName)"
VERSION="$(plist_value CFBundleShortVersionString)"
BUILD="$(plist_value CFBundleVersion)"
EXEC_NAME="$(plist_value CFBundleExecutable)"
MIN_OS="$(plist_value MinimumOSVersion)"
[ -n "$BUNDLE_ID" ] || fail "CFBundleIdentifier vazio no Info.plist."
[ "$BUNDLE_ID" = "$EXPECTED_BUNDLE_ID" ] || fail "bundle id '$BUNDLE_ID' difere do esperado '$EXPECTED_BUNDLE_ID'. Se você trocou o bundle id em project.yml, ajuste EXPECTED_BUNDLE_ID/BUNDLE_ID no workflow."
[ "$DISPLAY_NAME" = "Zerith" ] || echo "AVISO: CFBundleDisplayName='${DISPLAY_NAME:-<vazio>}' (esperado 'Zerith')."
[ -n "$EXEC_NAME" ] || EXEC_NAME="Zerith"
[ -n "$VERSION" ] || fail "CFBundleShortVersionString vazio."
[ -n "$BUILD" ] || fail "CFBundleVersion vazio."

BIN="$APP_PATH/$EXEC_NAME"
[ -f "$BIN" ] || fail "executável '$EXEC_NAME' ausente no bundle."
[ -x "$BIN" ] || fail "executável '$EXEC_NAME' sem permissão de execução."

# ── Info.plist: garantias de segurança/configuração do app ───────────────────
CAMERA_DESC="$(plist_value NSCameraUsageDescription)"
[ -n "$CAMERA_DESC" ] || fail "NSCameraUsageDescription ausente (o scanner de QR precisa da descrição de uso da câmera)."

URL_SCHEME="$(plist_value 'CFBundleURLTypes:0:CFBundleURLSchemes:0')"
[ "$URL_SCHEME" = "zerith" ] || fail "CFBundleURLSchemes[0]='${URL_SCHEME:-<vazio>}' (esperado 'zerith' para o deep link zerith://pair)."

ARBITRARY_LOADS="$(plist_value 'NSAppTransportSecurity:NSAllowsArbitraryLoads')"
[ "$ARBITRARY_LOADS" != "true" ] || fail "NSAllowsArbitraryLoads=true é proibido: produção só com HTTPS (exceções apenas para localhost/rede local)."

LAUNCH_COLOR="$(plist_value 'UILaunchScreen:UIColorName')"
[ "$LAUNCH_COLOR" = "LaunchBackground" ] || fail "UILaunchScreen:UIColorName='${LAUNCH_COLOR:-<vazio>}' (esperado LaunchBackground)."
LAUNCH_LOGO="$(plist_value 'UILaunchScreen:UIImageName')"
[ "$LAUNCH_LOGO" = "LaunchLogo" ] || fail "UILaunchScreen:UIImageName='${LAUNCH_LOGO:-<vazio>}' (esperado LaunchLogo)."

MULTITASKING="$(plist_value UIRequiresFullScreen)"
[ "$MULTITASKING" != "true" ] || echo "AVISO: UIRequiresFullScreen=true (o esperado é false para suportar iPad + rotação)."

ICON_NAME="$(plist_value 'CFBundleIcons:CFBundlePrimaryIcon:CFBundleIconName')"
if [ "$ICON_NAME" != "AppIcon" ]; then
  echo "AVISO: CFBundleIconName='${ICON_NAME:-<vazio>}' (esperado AppIcon)."
fi

# ── Recursos embutidos ───────────────────────────────────────────────────────
[ -f "$APP_PATH/Assets.car" ] || fail "Assets.car ausente: o catálogo de assets (AppIcon/LaunchLogo/cores) não foi compilado."
[ -f "$APP_PATH/Web/index.html" ] || fail "Web/index.html ausente no bundle: o build web não foi embutido (rode scripts/sync_web.py antes do xcodegen/xcodebuild)."
WEB_JS_COUNT=0
if [ -d "$APP_PATH/Web/assets" ]; then
  WEB_JS_COUNT="$(ls "$APP_PATH/Web/assets"/*.js 2>/dev/null | wc -l | tr -d ' ')"
fi
[ "$WEB_JS_COUNT" -ge 1 ] || fail "Web/assets/*.js ausente: bundle web incompleto."

# ── Executável Mach-O arm64 ──────────────────────────────────────────────────
FILE_OUT="$(file "$BIN")"
LIPO_OUT="$(lipo -info "$BIN" 2>&1 || true)"
case "$FILE_OUT" in
  *Mach-O*) ;;
  *) fail "executável não é Mach-O: $FILE_OUT" ;;
esac
case "$LIPO_OUT" in
  *arm64*) ;;
  *) fail "executável não contém arm64 (lipo: $LIPO_OUT)." ;;
esac
case "$FILE_OUT" in
  *arm64*) ;;
  *) fail "file não reporta arm64: $FILE_OUT" ;;
esac

# iOS arm64 binaries need an LC_CODE_SIGNATURE envelope. The build ran with
# CODE_SIGNING_ALLOWED=NO (no Apple certificate in CI), so apply an ad-hoc
# placeholder signature (identity "-"). ESign/Feather/AltStore/Sideloadly
# replace it with the user's certificate + provisioning profile; having a
# valid envelope also avoids installers that reject completely unsigned arm64
# binaries.
codesign --force --sign - --timestamp=none "$APP_PATH" >/dev/null 2>&1 \
  || fail "não foi possível aplicar a assinatura ad-hoc de placeholder em $APP_PATH."
codesign --verify --deep --strict --verbose=2 "$APP_PATH" >/dev/null 2>&1 \
  || fail "assinatura ad-hoc inválida em $APP_PATH."
SIGNING_STATUS="ad-hoc (identidade '-', sem certificado Apple; reassine com seu certificado antes de instalar)"

# ── Empacotamento Payload/Zerith.app → IPA ──────────────────────────────────
OUT_DIR="$(dirname "$OUT_IPA")"
mkdir -p "$OUT_DIR"
OUT_DIR="$(cd "$OUT_DIR" && pwd)"
OUT_IPA="$OUT_DIR/$(basename "$OUT_IPA")"

STAGE="$(mktemp -d "${TMPDIR:-/tmp}/zerith-ipa.XXXXXX")"
cleanup() { rm -rf "$STAGE"; }
trap cleanup EXIT

mkdir -p "$STAGE/Payload"
ditto "$APP_PATH" "$STAGE/Payload/Zerith.app"
rm -f "$OUT_IPA"
( cd "$STAGE" && zip -qry -X "$OUT_IPA" Payload )
[ -s "$OUT_IPA" ] || fail "falha ao criar o IPA em $OUT_IPA."
unzip -l "$OUT_IPA" > "$STAGE/ipa-list.txt"
grep -q 'Payload/Zerith.app/Info.plist' "$STAGE/ipa-list.txt" || fail "IPA sem Payload/Zerith.app/Info.plist."
grep -q 'Payload/Zerith.app/Web/index.html' "$STAGE/ipa-list.txt" || fail "IPA sem Payload/Zerith.app/Web/index.html."
grep -q "Payload/Zerith.app/$EXEC_NAME" "$STAGE/ipa-list.txt" || fail "IPA sem o executável Payload/Zerith.app/$EXEC_NAME."
grep -q 'Payload/Zerith.app/_CodeSignature/CodeResources' "$STAGE/ipa-list.txt" || fail "IPA sem Payload/Zerith.app/_CodeSignature/CodeResources (assinatura ad-hoc)."
# Verify the exact bytes that will be installed: unzip the final IPA and run
# codesign again, catching zip tools that drop symlinks/attributes/envelope.
mkdir -p "$STAGE/check"
unzip -q "$OUT_IPA" -d "$STAGE/check"
codesign --verify --deep --strict "$STAGE/check/Payload/Zerith.app" >/dev/null 2>&1 \
  || fail "assinatura ad-hoc inválida depois de descompactar o IPA."

SHA="$(shasum -a 256 "$OUT_IPA" | awk '{print $1}')"
SIZE="$(du -h "$OUT_IPA" | awk '{print $1}')"

echo
echo "=== Zerith.app validado ==="
echo "  bundle id : $BUNDLE_ID"
echo "  nome      : ${DISPLAY_NAME:-Zerith}"
echo "  versão    : $VERSION ($BUILD)  |  deployment target: ${MIN_OS:-?}"
echo "  executável: $FILE_OUT"
echo "  arquitetura: $LIPO_OUT"
echo "  assinatura: $SIGNING_STATUS"
echo "  web       : Web/index.html + $WEB_JS_COUNT arquivo(s) JS em Web/assets/"
echo "  ícone     : AppIcon (${ICON_NAME:-via Assets.car})"
echo
echo "=== IPA não assinado ==="
echo "  arquivo: $OUT_IPA ($SIZE)"
echo "  sha256 : $SHA"
echo "  Para instalar: reassine com seu certificado (Sideloadly, AltStore, Feather ou codesign+ldid). Veja apps/ios/README.md."
