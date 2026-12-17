#!/usr/bin/env bash
# install-vps.sh - instalador ADAPTAVEL do Zerith Gateway em VPS Linux com systemd --user.
#
# NAO e obrigatorio: o lead pode (e deve) revisar/adaptar antes de rodar. Nao usa
# root, nao instala pacotes, nao mexe no firewall e nao imprime segredos. Gera um
# agentToken aleatorio em arquivo 0600 na primeira execucao (nunca o ecoa).
#
# Uso:
#   sh deploy/install-vps.sh --mode proxy  --public-url https://gw.exemplo.com
#   sh deploy/install-vps.sh --mode native --public-url https://gw.exemplo.com:8443
#   sh deploy/install-vps.sh --help
#
# Modos:
#   proxy  (padrao, recomendado): TLS terminado por Caddy/nginx na mesma maquina.
#          O gateway escuta em 127.0.0.1:8443 (HTTP), trustProxy=true e publicUrl https.
#   native TLS nativo no gateway: escuta 0.0.0.0:8443 (HTTPS) usando
#          $STATE_DIR/tls/fullchain.pem e privkey.pem. Coloque o par valido nesses
#          caminhos (ou use deploy/sync-cert.sh) antes de iniciar; se faltar, o
#          instalador instala tudo mas NAO inicia o servico (evita crash-loop).
#
# Opcoes:
#   --mode proxy|native          modo de TLS (default: proxy)
#   --public-url URL             URL publica (obrigatoria em proxy; default native: https://<hostname>:<port>)
#   --port N                     porta do gateway (default: 8443)
#   --agent-id ID                agentId do config (default: pc-principal)
#   --agent-name NOME            nome exibido quando o agente esta offline (opcional)
#   --max-respond-bytes N        limite do envelope /agent/respond (opcional; default = maxBodyBytes = 2 MiB)
#   --prefix DIR                 onde o codigo e instalado (default: $HOME/zerith-gateway)
#   --state-dir DIR              estado e TLS (default: $HOME/.local/share/zerith-gateway)
#   --config-dir DIR             config e env (default: $HOME/.config/zerith-gateway)
#   --force                      sobrescreve config.json existente (NAO rotaciona o token)
#   --no-start                   apenas instala arquivos/config/unidade; nao inicia o servico
#   --linger                     tenta "loginctl enable-linger $USER" (pode pedir privilegio)
#   -h, --help                   esta ajuda
#
# O que e instalado:
#   $PREFIX/zerith-gateway.mjs, $PREFIX/src/**, $PREFIX/package.json, $PREFIX/deploy/sync-cert.sh
#   $CONFIG_DIR/config.json (0600) e $CONFIG_DIR/gateway.env (0600, com ZERITH_GATEWAY_AGENT_TOKEN)
#   ~/.config/systemd/user/zerith-gateway.service (ExecStart aponta para o node detectado)
#
# Para Docker/Caddy em container, veja o README (secao "Deploy"); este script e
# para instalacao direta na VPS. Requer Node.js >= 20 ja instalado.
set -euo pipefail

MODE="proxy"
PORT="8443"
PUBLIC_URL=""
AGENT_ID="pc-principal"
AGENT_NAME=""
MAX_RESPOND=""
PREFIX="${HOME}/zerith-gateway"
STATE_DIR="${HOME}/.local/share/zerith-gateway"
CONFIG_DIR="${HOME}/.config/zerith-gateway"
FORCE=0
DO_START=1
LINGER=0

log() { printf '%s install-vps: %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$*" >&2; }
die() { log "ERRO: $*"; exit 1; }
usage() { sed -n '2,44p' "$0" | sed 's/^# \{0,1\}//'; }

need_value() { [ $# -ge 2 ] && [ -n "${2:-}" ] || die "opcao $1 exige um valor"; }

while [ $# -gt 0 ]; do
  case "$1" in
    --mode) need_value "$@"; MODE="$2"; shift 2 ;;
    --mode=*) MODE="${1#*=}"; shift ;;
    --public-url) need_value "$@"; PUBLIC_URL="$2"; shift 2 ;;
    --public-url=*) PUBLIC_URL="${1#*=}"; shift ;;
    --port) need_value "$@"; PORT="$2"; shift 2 ;;
    --port=*) PORT="${1#*=}"; shift ;;
    --agent-id) need_value "$@"; AGENT_ID="$2"; shift 2 ;;
    --agent-id=*) AGENT_ID="${1#*=}"; shift ;;
    --agent-name) need_value "$@"; AGENT_NAME="$2"; shift 2 ;;
    --agent-name=*) AGENT_NAME="${1#*=}"; shift ;;
    --max-respond-bytes) need_value "$@"; MAX_RESPOND="$2"; shift 2 ;;
    --max-respond-bytes=*) MAX_RESPOND="${1#*=}"; shift ;;
    --prefix) need_value "$@"; PREFIX="$2"; shift 2 ;;
    --prefix=*) PREFIX="${1#*=}"; shift ;;
    --state-dir) need_value "$@"; STATE_DIR="$2"; shift 2 ;;
    --state-dir=*) STATE_DIR="${1#*=}"; shift ;;
    --config-dir) need_value "$@"; CONFIG_DIR="$2"; shift 2 ;;
    --config-dir=*) CONFIG_DIR="${1#*=}"; shift ;;
    --force) FORCE=1; shift ;;
    --no-start) DO_START=0; shift ;;
    --linger) LINGER=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) die "opcao desconhecida: $1 (use --help)" ;;
  esac
done

case "$MODE" in proxy|native) : ;; *) die "--mode deve ser proxy ou native" ;; esac
case "$PORT" in ''|*[!0-9]*) die "--port deve ser numerico" ;; esac
[ "$PORT" -ge 1 ] && [ "$PORT" -le 65535 ] || die "--port fora de 1..65535"
case "$PREFIX" in ''|'/'|"$HOME"|"$HOME/") die "--prefix invalido: $PREFIX" ;; esac
case "$AGENT_ID" in *[!A-Za-z0-9._:-]*|'') die "--agent-id invalido (use letras, numeros, . _ : -)" ;; esac
case "$AGENT_NAME" in *'"'*|*'\'*|*$'\n'*) die "--agent-name nao pode conter aspas, barra invertida ou quebra de linha" ;; esac
if [ -n "$MAX_RESPOND" ]; then case "$MAX_RESPOND" in *[!0-9]*) die "--max-respond-bytes deve ser inteiro" ;; esac; fi

if [ -z "$PUBLIC_URL" ]; then
  if [ "$MODE" = "native" ]; then PUBLIC_URL="https://$(hostname -f 2>/dev/null || hostname):${PORT}"; else die "--public-url e obrigatoria no modo proxy (ex.: https://gw.exemplo.com)"; fi
fi
case "$PUBLIC_URL" in http://*|https://*) : ;; *) die "--public-url deve comecar com http:// ou https://" ;; esac
case "$PUBLIC_URL" in *'"'*|*'\'*|*' '*) die "--public-url nao pode conter aspas, barra invertida ou espaco" ;; esac

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
SRC_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
[ -f "$SRC_DIR/zerith-gateway.mjs" ] && [ -d "$SRC_DIR/src" ] || die "nao encontrei o gateway em $SRC_DIR (rode a partir de gateway/deploy/)"

NODE_BIN="${NODE_BIN:-$(command -v node || true)}"
[ -n "$NODE_BIN" ] || die "node nao encontrado no PATH; instale Node.js >= 20"
NODE_MAJOR="$("$NODE_BIN" -p 'process.versions.node.split(".")[0]' 2>/dev/null || echo 0)"
[ "$NODE_MAJOR" -ge 20 ] || die "Node.js >= 20 e obrigatorio (encontrado: $("$NODE_BIN" --version 2>/dev/null || echo desconhecido))"
log "node: $("$NODE_BIN" --version) em $NODE_BIN"

# ---- diretorios ----
mkdir -p "$PREFIX" "$PREFIX/deploy" "$CONFIG_DIR" "$STATE_DIR" "$STATE_DIR/tls" "${HOME}/.config/systemd/user"
chmod 700 "$CONFIG_DIR" "$STATE_DIR" 2>/dev/null || true

# ---- codigo ----
cp "$SRC_DIR/zerith-gateway.mjs" "$PREFIX/zerith-gateway.mjs"
cp "$SRC_DIR/package.json" "$PREFIX/package.json"
cp "$SRC_DIR/config.example.json" "$PREFIX/config.example.json"
[ -f "$SRC_DIR/README.md" ] && cp "$SRC_DIR/README.md" "$PREFIX/README.md"
rm -rf "$PREFIX/src"
cp -R "$SRC_DIR/src" "$PREFIX/src"
cp "$SCRIPT_DIR/sync-cert.sh" "$PREFIX/deploy/sync-cert.sh"
cp "$SRC_DIR/deploy/zerith-gateway.service" "$PREFIX/deploy/zerith-gateway.service"
chmod +x "$PREFIX/deploy/sync-cert.sh" "$PREFIX/zerith-gateway.mjs" 2>/dev/null || true
log "codigo instalado em $PREFIX"

# ---- token do agente: reaproveita o existente; nunca imprime ----
ENV_FILE="$CONFIG_DIR/gateway.env"
if [ -f "$ENV_FILE" ] && grep -q '^ZERITH_GATEWAY_AGENT_TOKEN=.\+' "$ENV_FILE" 2>/dev/null; then
  log "gateway.env existente preservado (token nao rotacionado)"
else
  if command -v openssl >/dev/null 2>&1; then
    TOKEN="$(openssl rand -hex 32)"
  else
    TOKEN="$(head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n')"
  fi
  [ "${#TOKEN}" -ge 64 ] || die "falha ao gerar agentToken aleatorio"
  ( umask 077; printf 'ZERITH_GATEWAY_AGENT_TOKEN=%s\n' "$TOKEN" > "$ENV_FILE" )
  chmod 600 "$ENV_FILE"
  unset TOKEN
  log "agentToken aleatorio gerado em $ENV_FILE (0600); nao exibido"
fi

# ---- config.json ----
CONFIG_FILE="$CONFIG_DIR/config.json"
if [ -f "$CONFIG_FILE" ] && [ "$FORCE" -ne 1 ]; then
  log "config existente preservado: $CONFIG_FILE (use --force para regravar; o token em gateway.env nao muda)"
else
  AGENT_NAME_FIELD=""
  [ -n "$AGENT_NAME" ] && AGENT_NAME_FIELD=",
  \"agentName\": \"${AGENT_NAME}\""
  EXTRA=""
  [ -n "$MAX_RESPOND" ] && EXTRA=",
  \"maxAgentRespondBytes\": ${MAX_RESPOND}"
  if [ "$MODE" = "native" ]; then
    BIND="0.0.0.0"
    TLS_FIELDS=",
  \"tlsCert\": \"${STATE_DIR}/tls/fullchain.pem\",
  \"tlsKey\": \"${STATE_DIR}/tls/privkey.pem\""
    TRUST_PROXY="false"
  else
    BIND="127.0.0.1"
    TLS_FIELDS=""
    TRUST_PROXY="true"
  fi
  ( umask 077; cat > "$CONFIG_FILE" <<EOF
{
  "bind": "${BIND}",
  "port": ${PORT},
  "publicUrl": "${PUBLIC_URL}",
  "agentId": "${AGENT_ID}"${AGENT_NAME_FIELD},
  "agentToken": "<fornecido-por-ZERITH_GATEWAY_AGENT_TOKEN>",
  "stateFile": "${STATE_DIR}/state.json"${TLS_FIELDS},
  "pairTtlSeconds": 300,
  "maxBodyBytes": 2097152,
  "trustProxy": ${TRUST_PROXY},
  "logLevel": "info"${EXTRA}
}
EOF
  )
  chmod 600 "$CONFIG_FILE"
  log "config gravado em $CONFIG_FILE (0600); agentToken vem de $ENV_FILE"
fi

# ---- unidade systemd --user ----
UNIT_SRC="$SCRIPT_DIR/zerith-gateway.service"
UNIT_DEST="${HOME}/.config/systemd/user/zerith-gateway.service"
# O node detectado pode nao estar no PATH do systemd (nvm/fnm/volta): fixa o binario.
# (Se o caminho tiver espacos, mantem "/usr/bin/env node" e avisa para ajustar a unidade.)
NODE_EXEC="$NODE_BIN"
case "$NODE_EXEC" in *' '*) NODE_EXEC="/usr/bin/env node"; log "AVISO: caminho do node contem espacos (${NODE_BIN}); a unidade usara /usr/bin/env node -- ajuste ExecStart se necessario" ;; esac
sed -e "s|%h/zerith-gateway|${PREFIX}|g" -e "s|ExecStart=/usr/bin/env node |ExecStart=${NODE_EXEC} |" "$UNIT_SRC" > "$UNIT_DEST"
log "unidade instalada em $UNIT_DEST"

# ---- validacao (--check) com o token do env file ----
CHECK_OK=0
CHECK_OUT=""
if CHECK_OUT="$( set -a; . "$ENV_FILE"; set +a; "$NODE_BIN" "$PREFIX/zerith-gateway.mjs" --config "$CONFIG_FILE" --check 2>&1 )"; then
  CHECK_OK=1
  log "check OK: $CONFIG_FILE"
else
  log "AVISO: --check falhou (o servico nao sera iniciado agora):"
  printf '%s\n' "$CHECK_OUT" >&2
fi

# ---- systemd ----
if [ "$DO_START" -eq 1 ] && [ "$CHECK_OK" -eq 1 ]; then
  if command -v systemctl >/dev/null 2>&1 && systemctl --user daemon-reload >/dev/null 2>&1; then
    if systemctl --user enable --now zerith-gateway; then
      log "servico systemd --user 'zerith-gateway' habilitado e iniciado"
      if [ "$LINGER" -eq 1 ]; then
        if command -v loginctl >/dev/null 2>&1 && loginctl enable-linger "${USER:-$(id -un)}" >/dev/null 2>&1; then
          log "linger habilitado (o servico sobe no boot sem login)"
        else
          log "AVISO: nao foi possivel habilitar linger; rode manualmente: sudo loginctl enable-linger ${USER:-$(id -un)}"
        fi
      fi
    else
      log "AVISO: 'systemctl --user enable --now zerith-gateway' falhou; veja: journalctl --user -u zerith-gateway -n 50"
    fi
  else
    log "AVISO: systemd --user indisponivel nesta sessao; rode manualmente: systemctl --user daemon-reload && systemctl --user enable --now zerith-gateway"
  fi
elif [ "$DO_START" -eq 1 ]; then
  log "servico NAO iniciado: resolva o problema acima e rode: systemctl --user daemon-reload && systemctl --user enable --now zerith-gateway"
fi

# ---- resumo (sem segredos) ----
cat >&2 <<EOF

=== Zerith Gateway instalado (modo: ${MODE}) ===
  codigo:        ${PREFIX}/zerith-gateway.mjs
  config:        ${CONFIG_FILE}
  token agente:  ${ENV_FILE} (0600; NAO exibido)
  estado:        ${STATE_DIR}/state.json (criado no primeiro pareamento; 0600)
  URL publica:   ${PUBLIC_URL}
  escuta:        ${BIND}:${PORT}
  logs:          journalctl --user -u zerith-gateway -f
  recarregar TLS: systemctl --user reload zerith-gateway  (SIGHUP)
  testes:        cd ${PREFIX} && node --test test/   (se os testes forem copiados)
Proximos passos:
  - proxy: aponte Caddy/nginx para 127.0.0.1:${PORT} com flush imediato para SSE
    (Caddy: flush_interval -1) e mantenha ${PORT} fechado no firewall publico.
  - native: coloque fullchain.pem/privkey.pem em ${STATE_DIR}/tls/ (ou use
    ${PREFIX}/deploy/sync-cert.sh) e inicie o servico.
  - firewall: libere apenas 443/tcp (proxy) ou ${PORT}/tcp (native); o PC e o
    iPhone so fazem conexoes de saida.
  - pareie pelo PC: "zerith mobile serve ..." + "zerith mobile pair".
EOF
exit 0
