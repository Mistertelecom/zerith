#!/bin/sh
# sync-cert.sh - sincroniza certificado/chave TLS renovados para o diretorio do
# gateway e pede recarga (SIGHUP via systemd --user ou PID file). Nao embute
# segredos: todos os caminhos vem de variaveis de ambiente ou do hook do certbot.
#
# Quando usar:
#   - Gateway com TLS NATIVO (tlsCert/tlsKey no config): copia o par renovado
#     para DEST_DIR. O gateway detecta a mudanca (fs.watchFile) e recarrega;
#     o script tambem envia SIGHUP quando RELOAD_MODE=auto|systemd|pid.
#   - Gateway atras de Caddy/nginx (TLS terminado no proxy): o gateway NAO usa
#     tlsCert/tlsKey; este script nao e necessario para ele (o proxy cuida do
#     certificado). Use apenas se quiser espelhar os arquivos para outro uso.
#
# Exemplos:
#   # deploy hook do certbot:
#   #   /etc/letsencrypt/renewal-hooks/deploy/zerith-gateway.sh
#   #   (o certbot define RENEWED_LINEAGE; o script deriva fullchain/privkey)
#   SRC_CERT=/etc/letsencrypt/live/gw.exemplo.com/fullchain.pem \
#   SRC_KEY=/etc/letsencrypt/live/gw.exemplo.com/privkey.pem \
#   DEST_DIR="$HOME/.local/share/zerith-gateway/tls" \
#   GATEWAY_UNIT=zerith-gateway \
#   RELOAD_MODE=auto \
#   sh deploy/sync-cert.sh
#
#   # cron (diario, 03:17 UTC):
#   17 3 * * * SRC_CERT=/etc/letsencrypt/live/gw.exemplo.com/fullchain.pem SRC_KEY=/etc/letsencrypt/live/gw.exemplo.com/privkey.pem DEST_DIR=$HOME/.local/share/zerith-gateway/tls GATEWAY_UNIT=zerith-gateway RELOAD_MODE=auto /home/zerith/zerith-gateway/deploy/sync-cert.sh >> $HOME/.local/state/zerith-gateway/cert-sync.log 2>&1
#
# Variaveis:
#   SRC_CERT       caminho do fullchain.pem de origem (default: $RENEWED_LINEAGE/fullchain.pem)
#   SRC_KEY        caminho da privkey.pem de origem  (default: $RENEWED_LINEAGE/privkey.pem)
#   DEST_DIR       diretorio de destino (default: $HOME/.local/share/zerith-gateway/tls)
#   DEST_CERT_NAME nome do arquivo de destino (default: fullchain.pem)
#   DEST_KEY_NAME  nome do arquivo de destino (default: privkey.pem)
#   RELOAD_MODE    auto | systemd | pid | none (default: auto)
#   GATEWAY_UNIT   unidade systemd --user (default: zerith-gateway)
#   PID_FILE       caminho de um PID file do gateway (opcional; usado por auto/pid)
#   QUIET=1        nao loga quando nada mudou
#
# Saida: 0 = ok (ou nada mudou); !=0 = erro de leitura/copia/validacao/reload.
# Nunca imprime o conteudo da chave. Nao requer root se os arquivos de origem
# forem legiveis pelo usuario do gateway (ex.: copie com um hook root antes).
set -eu
umask 077

log() { printf '%s sync-cert: %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$*" >&2; }
die() { log "ERRO: $*"; exit 1; }

case "${1:-}" in
  -h|--help) sed -n '2,46p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
  '') : ;;
  *) die "argumento desconhecido: $1 (use --help)" ;;
esac

if [ -z "${SRC_CERT:-}" ] && [ -n "${RENEWED_LINEAGE:-}" ]; then SRC_CERT="$RENEWED_LINEAGE/fullchain.pem"; fi
if [ -z "${SRC_KEY:-}" ] && [ -n "${RENEWED_LINEAGE:-}" ]; then SRC_KEY="$RENEWED_LINEAGE/privkey.pem"; fi
: "${DEST_DIR:=$HOME/.local/share/zerith-gateway/tls}"
: "${DEST_CERT_NAME:=fullchain.pem}"
: "${DEST_KEY_NAME:=privkey.pem}"
: "${RELOAD_MODE:=auto}"
: "${GATEWAY_UNIT:=zerith-gateway}"
: "${QUIET:=0}"

[ -n "${SRC_CERT:-}" ] || die "SRC_CERT nao definido (e RENEWED_LINEAGE ausente). Veja --help."
[ -n "${SRC_KEY:-}" ] || die "SRC_KEY nao definido (e RENEWED_LINEAGE ausente). Veja --help."
[ -r "$SRC_CERT" ] || die "certificado de origem ilegivel: $SRC_CERT"
[ -r "$SRC_KEY" ] || die "chave de origem ilegivel: $SRC_KEY"
[ -s "$SRC_CERT" ] || die "certificado de origem vazio: $SRC_CERT"
[ -s "$SRC_KEY" ] || die "chave de origem vazia: $SRC_KEY"

# Sanidade minima: evita instalar arquivo truncado/lixo por cima do par valido.
grep -q 'BEGIN CERTIFICATE' "$SRC_CERT" || die "origem nao parece um certificado PEM: $SRC_CERT"
grep -q 'PRIVATE KEY' "$SRC_KEY" || die "origem nao parece uma chave PEM: $SRC_KEY"

DEST_CERT="$DEST_DIR/$DEST_CERT_NAME"
DEST_KEY="$DEST_DIR/$DEST_KEY_NAME"
TMP_CERT="$DEST_CERT.tmp.$$"
TMP_KEY="$DEST_KEY.tmp.$$"
cleanup() { rm -f "$TMP_CERT" "$TMP_KEY" 2>/dev/null || true; }
trap cleanup EXIT HUP INT TERM

mkdir -p "$DEST_DIR" 2>/dev/null || die "nao foi possivel criar $DEST_DIR"
chmod 700 "$DEST_DIR" 2>/dev/null || true

changed=0
# Comparacao em ifs aninhados (mais portatil que uma cadeia longa de && com cmp).
same_pair=0
if [ -f "$DEST_KEY" ] && [ -f "$DEST_CERT" ]; then
  if cmp -s "$SRC_KEY" "$DEST_KEY"; then
    if cmp -s "$SRC_CERT" "$DEST_CERT"; then
      same_pair=1
    fi
  fi
fi
if [ "$same_pair" = "1" ]; then
  [ "$QUIET" = "1" ] || log "sem alteracoes em $DEST_DIR (nada a fazer)"
else
  # Copia para temporarios no MESMO diretorio e renomeia (atomico). Chave primeiro,
  # certificado depois; o gateway so aplica o par quando ambos validam.
  cp "$SRC_KEY" "$TMP_KEY" || die "falha ao copiar chave"
  chmod 600 "$TMP_KEY" 2>/dev/null || true
  mv -f "$TMP_KEY" "$DEST_KEY" || die "falha ao instalar chave em $DEST_KEY"
  cp "$SRC_CERT" "$TMP_CERT" || die "falha ao copiar certificado"
  chmod 644 "$TMP_CERT" 2>/dev/null || true
  mv -f "$TMP_CERT" "$DEST_CERT" || die "falha ao instalar certificado em $DEST_CERT"
  chmod 600 "$DEST_KEY" 2>/dev/null || true
  chmod 644 "$DEST_CERT" 2>/dev/null || true
  changed=1
  log "par TLS atualizado em $DEST_DIR (chave 0600, certificado 0644)"
fi

# --- Recarga ---
reload_systemd() {
  command -v systemctl >/dev/null 2>&1 || return 2
  systemctl --user is-active --quiet "$GATEWAY_UNIT" 2>/dev/null || return 3
  systemctl --user reload "$GATEWAY_UNIT" >/dev/null 2>&1 || return 1
  return 0
}
reload_pid() {
  [ -n "${PID_FILE:-}" ] && [ -r "$PID_FILE" ] || return 2
  pid="$(tr -cd '0-9' < "$PID_FILE")"
  [ -n "$pid" ] || return 2
  kill -0 "$pid" 2>/dev/null || return 3
  kill -HUP "$pid" 2>/dev/null || return 1
  return 0
}

case "$RELOAD_MODE" in
  none)
    [ "$QUIET" = "1" ] || log "RELOAD_MODE=none: sem sinal de recarga (o watcher do gateway detecta a mudanca)"
    ;;
  systemd)
    if reload_systemd; then log "SIGHUP enviado via systemctl --user reload $GATEWAY_UNIT"
    else die "falha ao recarregar $GATEWAY_UNIT via systemd --user (unidade ativa? enable-linger?)"; fi
    ;;
  pid)
    if reload_pid; then log "SIGHUP enviado ao PID em $PID_FILE"
    else die "falha ao enviar SIGHUP via PID_FILE=${PID_FILE:-<vazio>}"; fi
    ;;
  auto)
    if [ -n "${PID_FILE:-}" ] && reload_pid; then log "SIGHUP enviado ao PID em $PID_FILE"
    elif reload_systemd; then log "SIGHUP enviado via systemctl --user reload $GATEWAY_UNIT"
    else
      # Sem systemd/PID ativo: o gateway com TLS nativo recarrega sozinho pelo watcher.
      [ "$QUIET" = "1" ] || log "sem recarga explicita (unidade inativa ou sem PID_FILE); o watcher do gateway recarrega os arquivos automaticamente"
    fi
    ;;
  *) die "RELOAD_MODE invalido: $RELOAD_MODE (use auto|systemd|pid|none)" ;;
esac

exit 0
