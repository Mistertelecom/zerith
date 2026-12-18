# Zerith Gateway

Gateway de nuvem autocontido do **Zerith Mobile**, implementado em **Node.js ESM sem nenhuma dependência externa** (roda no Node 20 da VPS; testado localmente no Node v26.14.0). É o ponto de encontro entre o iPhone e o PC:

```text
iPhone (WKWebView + SwiftUI)            PC (zerith mobile serve) — nenhuma porta aberta
   │  HTTPS + SSE  (Bearer do dispositivo)          ▲
   ▼                                                 │  HTTPS de saída (long-poll + respond/events; Bearer do agente)
gateway na VPS ── estado: dispositivos (hash) em state.json; streams SSE/códigos/fila em memória
```

O gateway **não** acessa bancos nem arquivos do PC: encaminha comandos `{id, method, path, headers, body}` via long-poll e devolve a resposta do PC. Eventos de turno chegam por `POST /agent/events`, ficam em buffer por `turnId` (TTL 30 min) e são servidos via SSE com replay por `after`/`Last-Event-ID`.

Contrato fonte única: [`docs/mobile-protocol.md`](../docs/mobile-protocol.md). A versão **1.2.0** do gateway implementa também o adendo [`docs/mobile-extensions.md`](../docs/mobile-extensions.md) §"Gateway — dispositivos pareados" (gestão/revogação de dispositivos e cabeçalhos de segurança — ver §3.3 e §7). Este README documenta a implementação, as decisões de compatibilidade para pontos ambíguos do contrato e o deploy.

---

## 1. Requisitos e execução rápida

- Node.js **>= 20** (o gateway usa `node:http(s)`, `node:tls`, `node:crypto`, `fs.watchFile`, `server.closeAllConnections`). Zero pacotes npm; não há `npm install`.
- Um arquivo de configuração JSON (ver [`config.example.json`](config.example.json)).

```bash
# 1) config local (exemplo mínimo; para produção veja §8)
cp gateway/config.example.json /tmp/zerith-gateway.json
# edite: publicUrl, agentToken (ou use ZERITH_GATEWAY_AGENT_TOKEN), stateFile, tlsCert/tlsKey (ou remova ambos p/ HTTP)

# 2) validação sem subir o servidor
ZERITH_GATEWAY_AGENT_TOKEN="$(openssl rand -hex 32)" \
  node gateway/zerith-gateway.mjs --config /tmp/zerith-gateway.json --check

# 3) subir
ZERITH_GATEWAY_AGENT_TOKEN="<mesmo token>" \
  node gateway/zerith-gateway.mjs --config /tmp/zerith-gateway.json

# 4) saúde
curl -s http://127.0.0.1:8443/healthz
curl -s http://127.0.0.1:8443/v1/ping

# 5) testes (node:test; porta efêmera; sem dependências)
node --test gateway/test/
```

CLI:

| Comando | Efeito |
| --- | --- |
| `node gateway/zerith-gateway.mjs --config <arquivo>` | Sobe o gateway. `ZERITH_GATEWAY_CONFIG` substitui `--config`; `ZERITH_GATEWAY_LOG_LEVEL` sobrescreve `logLevel`. |
| `... --config <arquivo> --check` | Valida config, token, certificado/chave TLS e `state.json` (se existir); imprime resumo sem segredos; exit 0/1. |
| `... --version` | `zerith-gateway 1.2.0`. |
| `... --help` | Ajuda. |
| `SIGINT` / `SIGTERM` | Shutdown limpo: para timers, encerra SSE, responde `503 gateway_unavailable` aos pedidos pendentes, libera long-poll com lista vazia, fecha o servidor, persiste estado e sai com código 0. Segundo sinal ou 8 s sem terminar → saída forçada. |
| `SIGHUP` | Recarrega certificado/chave TLS dos arquivos configurados sem reiniciar (equivale a `reloadTls('manual')`). |

Códigos de saída do processo: `0` ok/shutdown limpo; `1` erro de config/`--check`/`startup_failed`/exceção; `2` erro de uso da CLI. Erros antes do logger (CLI/config) saem como **uma linha JSON em stderr** (`event: "cli_error" | "config_error" | "check_failed" | "fatal"`); depois do logger, tudo vai para **stdout** como JSON Lines.

---

## 2. Configuração

Campos do contrato (todos validados; erros nunca ecoam o `agentToken`):

| Campo | Default | Descrição |
| --- | --- | --- |
| `bind` | `"0.0.0.0"` | IP/hostname de escuta (`"127.0.0.1"` atrás de proxy; `"0.0.0.0"` em container). |
| `port` | `8443` | Porta (0 = efêmera, usada em testes). |
| `publicUrl` | obrigatório | Origem pública **sem caminho/query** (ex.: `https://gw.exemplo.com`). É o `gatewayUrl`/`gateway.url` devolvido ao app. Barra final é normalizada. |
| `agentId` | obrigatório | Id lógico do agente único (ex.: `pc-principal`). Códigos de pareamento são ligados a ele. |
| `agentToken` | — | Segredo Bearer do PC/agente. **32+ caracteres ASCII imprimíveis aleatórios** (recomendado: `openssl rand -hex 32`). Preferível fornecer por `ZERITH_GATEWAY_AGENT_TOKEN` (env tem precedência). Placeholders (`<...>`, `TROQUE...`) são rejeitados. |
| `stateFile` | obrigatório | Caminho do `state.json` (dispositivos/hashes). Caminhos relativos são resolvidos a partir do diretório do config. |
| `tlsCert` / `tlsKey` | ausentes | Par PEM para **TLS nativo**. Ambos juntos ou nenhum; ausentes = HTTP (proxy reverso ou dev). |
| `pairTtlSeconds` | `300` | Validade do código de pareamento em segundos (`expiresAt = agora + pairTtlSeconds*1000`; `expiresIn = pairTtlSeconds`). |
| `maxBodyBytes` | `2097152` (2 MiB) | Limite de corpo JSON de todas as requisições recebidas (exceto `respond`, que tem limite próprio). |
| `maxDevices` | `32` | (v1.2, opcional) Limite de dispositivos pareados. Pareamento além disso → `409 too_many_devices` (o código não é consumido). Ver §3.3/§4. |

Extensões opcionais (todas com default seguro; não são necessárias no dia a dia):

| Campo | Default | Descrição |
| --- | --- | --- |
| `agentTokenFile` | — | Alternativa a `agentToken`/env: lê o token de um arquivo (trim). `env` > `agentToken` > `agentTokenFile`. |
| `agentName` | `agentId` | Nome exibido em `agent.name` antes do primeiro poll (ex.: `"PC-Marina"`). Depois vale o `agent.name` informado pelo conector. |
| `maxAgentRespondBytes` | = `maxBodyBytes` | Limite do envelope de `POST /agent/respond` (`{id,status,headers,body}` **inclui a resposta do PC**). Aumente (ex.: `6291456`) se o PC puder devolver respostas grandes (ex.: sessão com muitas mensagens). Acima do limite → `413 payload_too_large` ao agente. |
| `trustProxy` | `false` | `true` = usa a **última** entrada de `X-Forwarded-For` como IP do cliente (rate-limit por IP real). Habilite **somente** atrás de proxy reverso confiável (Caddy/nginx). Sem isso, o IP é o do socket (atrás de proxy, todos compartilham o IP do proxy). |
| `agentPollMaxMs` | `25000` | Teto do `waitMs` do long-poll (e default quando `waitMs` é omitido/inválido). |
| `agentPresenceTtlMs` | `45000` | Presença após o último contato (`poll`/`respond`/`events`) ou enquanto houver poll pendurado. Expirou → agente offline; pedidos pendentes recebem `502`. |
| `forwardTimeoutMs` | `95000` | Timeout total de um pedido encaminhado (fila + execução + resposta do PC) → `504 agent_timeout`. Também é o TTL de comandos órfãos. |
| `bodyTimeoutMs` | `30000` | Tempo máximo para receber o corpo de uma requisição → `408 request_timeout`. |
| `sseHeartbeatMs` | `15000` | Intervalo do heartbeat `: ping` no SSE. |
| `streamTtlMs` | `1800000` (30 min) | TTL do buffer/stream desde o último evento. Stream terminal é retido para replay por esse período e então coletado (GC). |
| `streamGcIntervalMs` | `60000` | Intervalo do GC de streams. |
| `maxEventsPerStream` | `10000` | Máximo de eventos retidos por stream (os mais antigos são descartados). |
| `maxStreamBytes` | `16777216` (16 MiB) | Máximo de bytes de `data`+envelope por stream (preserva sempre o evento mais recente). |
| `maxStreams` | `2000` | Streams simultâneos. Ao criar um novo acima disso, despeja o stream ocioso mais antigo (sem listeners); se todos tiverem listeners → `503 gateway_unavailable` em `/agent/events`. |
| `maxSsePendingBytes` | `16777216` | Buffer de saída tolerado por cliente SSE lento; acima disso a conexão é derrubada (o cliente reconecta com `Last-Event-ID` e recebe o replay). |
| `sseCloseOnTerminal` | `false` | `false`: a conexão SSE continua aberta (com heartbeats) após o terminal, como manda o modelo de replay; o app fecha ao receber `done`/`failed`/`cancelled`. `true`: o gateway encerra o SSE (EOF) depois de entregar o terminal (ou imediatamente se `after >= último seq` de um stream terminal). |
| `pairRateLimitMax` | `10` | Falhas de pareamento permitidas por IP dentro da janela; a tentativa seguinte na janela → `429`. |
| `pairRateLimitWindowMs` | `60000` | Janela do rate-limit (sliding/fixa por IP: reinicia quando `now - windowStart >= janela`). |
| `maxActivePairingCodes` | `5` | Códigos ativos (não usados, não expirados) por agente. Ao criar o 6º, o mais antigo é invalidado. |
| `tlsReloadIntervalMs` | `5000` | Polling do `fs.watchFile` e intervalo de retry quando uma recarga TLS falha. |
| `statePersistDelayMs` | `3000` | Debounce para persistir `lastSeenAt` dos dispositivos (flush garantido no shutdown). |
| `logLevel` | `"info"` | `debug` \| `info` \| `warn` \| `error` \| `silent`. |
| `sweepIntervalMs` | `max(10, min(1000, floor(agentPresenceTtlMs/4)))` | Intervalo da varredura de presença/limpeza (normalmente não precisa ajustar). |

Observações:

- `ZERITH_GATEWAY_AGENT_TOKEN` (env) tem precedência sobre `agentToken`; env vazio/whitespace cai para o config. `agentToken` é trimado; não pode conter espaços internos.
- Caminhos relativos (`stateFile`, `tlsCert`, `tlsKey`, `agentTokenFile`) são resolvidos a partir do diretório do arquivo de config.
- Campos desconhecidos geram `config_warning` no log e são ignorados (não quebram deploy com campos extras).
- Validações de coerência: `https` sem TLS → warning (assume proxy reverso); `http` com TLS → warning; `trustProxy=true` com bind não-loopback → warning.

---

## 3. Rotas

Todas as respostas incluem CORS (`Access-Control-Allow-Origin: *`, `Access-Control-Allow-Headers: Authorization, Content-Type, Last-Event-ID, Accept, Cache-Control`, `Access-Control-Allow-Methods: GET,POST,PATCH,DELETE,OPTIONS`, `Access-Control-Expose-Headers: Content-Type`). `OPTIONS *` (qualquer caminho) → `204` + `Access-Control-Max-Age: 86400`. Respostas JSON usam `Content-Type: application/json; charset=utf-8`, `Cache-Control: no-store` e `X-Request-Id` (correlação nos logs). Erros: `{error: "<pt-BR>", code: "snake_case"}`.

**Cabeçalhos de segurança (v1.2) em TODAS as respostas** — JSON, erros (400/401/404/405/409/413/…), `204`/OPTIONS, respostas encaminhadas do PC (inclusive 204/4xx/5xx), SSE, e até a resposta crua `400` de requisição HTTP malformada (`clientError`):

| Cabeçalho | Valor |
| --- | --- |
| `X-Content-Type-Options` | `nosniff` |
| `X-Frame-Options` | `DENY` |
| `Referrer-Policy` | `no-referrer` |
| `Permissions-Policy` | `camera=(),microphone=(),geolocation=()` |
| `Strict-Transport-Security` | `max-age=31536000` — **somente quando `publicUrl` é `https://`** (inclusive atrás de proxy TLS; em `http://` de dev/testes não é enviado) |

Os cabeçalhos do gateway são aplicados via `setHeader` antes do roteamento e mesclados ao `writeHead`; a allowlist de headers do PC não inclui nenhum deles, então o PC não consegue afrouxá-los (ex.: `X-Frame-Options: SAMEORIGIN` vindo do PC é descartado). CORS continua `Access-Control-Allow-Origin: *` (autenticação é Bearer, sem cookies/credenciais ambientais; outro site não consegue ler o token). `Access-Control-Allow-Headers` aceita `Cache-Control`.

### 3.1 Públicas

| Rota | Resposta |
| --- | --- |
| `GET /healthz` | `200 {ok:true, service:"zerith-gateway", version:"1.2.0", time:<epoch ms>}` |
| `GET /v1/ping` | `200 {ok:true, service, version, protocol:1, time, agentOnline:boolean}` — não revela nome/id do agente. |
| `POST /v1/pair` | Ver §4. |
| `OPTIONS *` | `204` + CORS. |

### 3.2 Agente (`Authorization: Bearer <agentToken>`)

| Rota | Comportamento |
| --- | --- |
| `POST /v1/pairing-codes` | Body `{}` ou vazio (JSON inválido → 400). → `200 {code:"XXXX-XXXX", expiresAt, expiresIn, gatewayUrl}`. Pode ser chamado direto via HTTPS pelo backend do PC. **Não** altera a presença do agente. |
| `POST /agent/poll` | Body `{agent:{name,platform,version}, waitMs?}` (body vazio/`{}` tolerado). `waitMs` clampado em `[0, agentPollMaxMs]`; ausente/inválido → `agentPollMaxMs`. Se há fila, entrega imediatamente; senão segura até comando, `waitMs` ou desconexão. → `200 {commands:[{id,method,path,headers,body}], serverTime}`. |
| `POST /agent/respond` | Body `{id,status,headers?,body}` → `204` vazio. `id` desconhecido/expirado/duplicado → `204` (idempotente). |
| `POST /agent/events` | Body `{turnId,type,data}` → `202 {ok:true,seq}`; `409 turn_already_terminal` após terminal; `400 bad_request` para `turnId`/`type` inválidos. |

Detalhes do poll/comandos:

- `commands` pode trazer vários comandos em lote (tudo o que estiver na fila no momento). `id` = `cmd_<24 hex>`; `path` inclui query string e começa com `/v1/`; `body` é string UTF-8 (`""` sem corpo); `headers` traz **somente** `content-type`, `accept` e `x-zerith-*` do pedido original — nunca `Authorization`, `Cookie`, `Host` ou outros cabeçalhos.
- Um novo poll substitui o anterior: o antigo recebe `{commands:[], serverTime}` e o novo segue (reconexão do conector não derruba presença nem perde comandos).
- Se a resposta do poll cair antes de ser flushada para o socket, os comandos ainda não respondidos voltam para a frente da fila e são entregues no próximo poll (até o timeout de 95 s).
- Presença = poll pendurado **ou** contato autenticado (`poll`, `respond`, `events`) há <= `agentPresenceTtlMs`. `POST /v1/pairing-codes` **não** conta como presença. `agent.name/platform/version` vêm do último poll (saneados: nome ≤ 64 chars sem controles/bidi; plataforma `[a-z0-9_-]` ≤ 24; versão ≤ 32); `agent.id` é sempre o `agentId` do config (o body não troca a identidade). `lastSeenAt` (ms) é memória: `null` até o primeiro contato e `null` após reinício.
- `respond`: `status` inteiro `200–599`; para `id` conhecido, `status` inválido → `400` e o comando **continua pendente** (o PC pode reenviar). `body` string; ausente/null → `""`; outro tipo JSON → serializado. `204`/`304`/`HEAD` não enviam corpo. `headers` do PC passam por allowlist: `Content-Type`, `Cache-Control`, `ETag`, `Last-Modified`, `Retry-After`, `Location` e `x-zerith-*` (até 32); `Set-Cookie`, `Connection`, `Transfer-Encoding`, `Content-Length` etc. do PC são descartados; `Content-Length` é recalculado e `X-Request-Id`/`X-Content-Type-Options` são do gateway. Sem `Content-Type` do PC e com corpo não vazio → `application/json; charset=utf-8`. Sem `Cache-Control` do PC e status < 400 → `no-store`.
- `events`: `turnId` `[A-Za-z0-9][A-Za-z0-9._-]{0,127}`; `type` `[a-z][a-z0-9_]{0,63}` (aceita qualquer tipo nesse formato, incluindo os do contrato e futuros); `data` é qualquer JSON preservado byte a byte em valor (ausente → `null`). O gateway atribui `seq` crescente por stream começando em 1, de forma síncrona (ordem de chegada = ordem de `seq`).
- **Exatamente um terminal por turno**: `done`, `failed` e `cancelled` marcam o stream como terminal. Qualquer evento posterior (inclusive outro terminal) → `409 {error, code:"turn_already_terminal"}` e **não** consome `seq`. O conector deve tratar `409` como "turno já finalizado" e parar de publicar naquele `turnId`.

### 3.3 Dispositivos pareados (v1.2 — `Authorization: Bearer <deviceToken>`)

Rotas de gestão atendidas pelo **próprio gateway** (nunca encaminhadas ao PC), conforme [`docs/mobile-extensions.md`](../docs/mobile-extensions.md):

| Rota | Comportamento |
| --- | --- |
| `GET /v1/devices` | `200 {devices:[{id,name,platform,createdAt,lastSeenAt,current:boolean}], currentDeviceId}`. **Nunca** inclui hash/token. Ordem: dispositivo atual primeiro, depois `lastSeenAt` desc (desempate: `createdAt` desc, `id` asc). Atualiza `lastSeenAt` do dispositivo atual (em memória na hora; persistência debounced + flush no shutdown). |
| `DELETE /v1/devices/:id` | `200 {ok:true, revokedCurrent:boolean}`. Remove o dispositivo do estado persistido (escrita atômica antes de responder). Se o alvo for o atual, `revokedCurrent:true` e o Bearer deixa de valer nas próximas chamadas. Id desconhecido → `404 {error, code:"not_found"}` (estado intacto). |
| `POST /v1/devices/revoke-others` | `200 {ok:true, revoked:number}`. Remove todos os dispositivos **exceto o atual** (o do Bearer) em uma única gravação atômica; `revoked` é a quantidade removida (0 se só havia o atual; idempotente). Body/headers são ignorados. |

Regras e decisões:

- **Ator = Bearer, sempre.** Qualquer dispositivo pareado pode revogar outro dispositivo ou a si mesmo (a UI lista os dispositivos e oferece "revogar" / "remover outros"). "Um dispositivo nunca revoga em nome de outro": a identidade do ator vem exclusivamente do `Authorization`; query string, headers como `X-Device-Id`/`X-Zerith-Device-Id` e body são ignorados. `revokedCurrent` é `true` somente quando o alvo (`:id`) é o próprio dispositivo do Bearer. Um token já revogado não age (401).
- **Efeito imediato**: a remoção é feita em memória de forma síncrona e persistida antes da resposta. O token do dispositivo revogado passa a receber `401 unauthorized` em `/v1/me`, `/v1/devices`, SSE e rotas encaminhadas já na chamada seguinte; `/v1/devices` deixa de listá-lo e o `state.json` deixa de contê-lo.
- **Conexões já abertas**: um SSE/requisição encaminhada que já estava em andamento quando o dispositivo foi revogado não é interrompido (a autenticação ocorre na abertura); novas chamadas é que são negadas. Para cortar o acesso de um aparelho perdido, revogue-o (o app dele recebe 401 na próxima chamada/SSE).
- **Falha de disco**: se a gravação atômica falhar, a remoção é revertida em memória (nada muda), o erro é logado (`state_save_failed`) e a resposta é `500 {error, code:"internal_error"}`; o cliente pode tentar de novo. Assim como no pareamento, a resposta 200 só sai depois de persistido.
- **Namespace `/v1/devices` é do gateway**: `GET /v1/devices` (outros métodos → `405`, `Allow: GET`); `POST /v1/devices/revoke-others` (outros métodos → `405`, `Allow: POST`); `DELETE /v1/devices/:id` (outros métodos → `405`, `Allow: DELETE`); `/v1/devices/` ou `/v1/devices/a/b` → `404 not_found`. Nada em `/v1/devices*` é encaminhado ao PC; apenas caminhos fora do namespace (ex.: `/v1/devicesx`) seguem o encaminhamento genérico. `OPTIONS` continua respondendo `204` globalmente sem auth. Sem Bearer válido nas rotas de dispositivo → `401 unauthorized` (os 405 de método são checados antes do handler).
- **Limite**: no máximo `maxDevices` (32 por padrão) dispositivos pareados. Com o limite cheio, `POST /v1/pair` com código válido → `409 {error, code:"too_many_devices"}` (ver §4). Para liberar vaga, revogue algum dispositivo.
- **Logs** (info, sem tokens/nomes): `device_revoked` com `requestId`, `actorDeviceId`, `deviceId`, `revokedCurrent`; `device_revoked_others` com `requestId`, `actorDeviceId`, `count`. Listagem em `debug`: `devices_listed` (`actorDeviceId`, `count`); alvo inexistente em `debug`: `device_revoke_not_found`. Nenhum token/hash/código é logado.
- O body de `DELETE`/`revoke-others` é drenado e ignorado; não é necessário `Content-Type`.

### 3.4 Dispositivo (`Authorization: Bearer <deviceToken>`)

| Rota | Comportamento |
| --- | --- |
| `GET /v1/me` | `200 {device:{id,name,platform,createdAt}, agent:{id,name,platform,version,online,lastSeenAt}, gateway:{url,version,time}}`. Atualiza `lastSeenAt` do dispositivo (persistência debounced). |
| `GET /v1/turns/:turnId/events` | SSE (ver §6). `Last-Event-ID` e `?after=`. |
| Demais `/v1/*` | Encaminhadas ao PC (ver §5). |

### 3.5 Rotas local-only e inexistentes

- `GET /v1/health` e `POST /v1/pairing` existem **somente** na API local do PC. O gateway responde `404 not_found` e **não encaminha** (o contrato diz que `/v1/health` não é encaminhada e que `/v1/pairing` é somente API local / o app nunca a chama pelo gateway).
- Qualquer outra rota `/v1/*` autenticada é encaminhada ao PC (inclusive desconhecidas — o PC decide o 404).
- Rotas fora de `/v1/*`, `/agent/*`, `/healthz` → `404 not_found`. Método errado em rota existente → `405 {code:"method_not_allowed"}` com `Allow`.
- `/v1/turns/:id/events` só é servida pelo gateway em `GET`; outros métodos nesse caminho caem no encaminhamento genérico (o PC responde como quiser).

---

## 4. Pareamento

1. O PC chama `POST /v1/pairing-codes` com `Authorization: Bearer <agentToken>` (por HTTPS, direto no gateway; o backend Rust faz isso). O gateway gera um código de 8 símbolos do alfabeto `ABCDEFGHJKLMNPQRSTUVWXYZ23456789` (sem `I/O/0/1`), exibido `XXXX-XXXX`, com 40 bits de entropia, TTL `pairTtlSeconds`, uso único, máximo 5 ativos por agente.
2. O backend monta o `deepLink` (`zerith://pair?d=...`) — **não é responsabilidade do gateway**; o gateway devolve apenas `gatewayUrl`.
3. O app envia `POST /v1/pair {code, deviceName, platform}` (sem Bearer). O gateway aceita o código **com ou sem hífen/espaços, case-insensitive**.
4. Sucesso → `200 {deviceToken, device:{id,name,platform,createdAt}, agent:{id,name,platform,version,online}, gateway:{url}}`. `deviceToken` = 32 bytes aleatórios (base64url, 43 chars) e **só é devolvido aqui**. O gateway persiste apenas `tokenHash = SHA-256(token)`.
5. `POST /v1/pairing-codes` funciona com o agente offline; o campo `agent.online` do pareamento reflete a presença no instante da resposta.

Regras e decisões:

- **Uso único sob concorrência**: o código é marcado como usado de forma síncrona antes de qualquer `await`; N pareamentos simultâneos com o mesmo código → exatamente 1 vence.
- **Falhas** (contam para o rate-limit): código com formato inválido ou fora do alfabeto → `401 pair_invalid`; desconhecido/usado/evictado → `401 pair_invalid`; expirado → `410 pair_expired`. Código expirado é mantido por 10 min para continuar respondendo `410`; depois é purgado (passa a `401`).
- **Não contam** como falha: JSON inválido, corpo não-objeto, `code` ausente/não-string/vazio → `400 bad_request` (o rate-limit é verificado antes e depois da leitura do corpo).
- **Rate-limit por IP**: janela fixa de `pairRateLimitWindowMs` (60 s) com `pairRateLimitMax` (10) falhas. As 10 primeiras falhas retornam `401`/`410`; quando o contador atinge 10, as tentativas seguintes na janela → `429 {code:"rate_limited"}` com `Retry-After` em segundos (mesmo que o código seja válido). Janela expirada → contador zera. Sucesso não zera o contador. IP = socket por padrão; com `trustProxy: true`, a **última** entrada de `X-Forwarded-For` (a acrescentada pelo proxy confiável; entradas anteriores podem ser forjadas pelo cliente).
- **Até 5 ativos**: ao criar o 6º código ativo, o mais antigo é evictado (invalidado) e o novo é emitido; códigos expirados/usados não contam. Escolha de compatibilidade para não bloquear o CLI que gera códigos em sequência.
- **Limite de 32 dispositivos pareados (v1.2)**: com `devices.length >= maxDevices` (32), um `POST /v1/pair` com código **válido** → `409 {error:"Limite de 32 dispositivos pareados atingido. Revogue algum dispositivo antes de parear outro.", code:"too_many_devices"}`. O código **não é consumido** e continua utilizável depois de revogar um dispositivo (dentro do TTL); o 409 **não conta** como falha de rate-limit nem altera o estado. A checagem ocorre depois de validar formato/expiração do código (código inválido/expirado continua `401`/`410` e conta falha) e é rechecada de forma atômica no `DeviceStore.addDevice` — pareamentos concorrentes nunca ultrapassam o limite (no máximo um vence a última vaga; os demais recebem `409` e têm seus códigos preservados). `maxDevices` é configurável (default 32).
- **`deviceName`**: sanitizado (NFC, remove controles C0/C1, marcas bidi/zero-width, colapsa espaços, trim) e limitado a **64 code points** (sem quebrar pares surrogate); vazio/não-string → `"Dispositivo"`. **`platform`**: minúscula, `[a-z0-9_-]`, até 24 chars; vazio/inválido → `"ios"`.
- Falha ao persistir o dispositivo → `500 {code:"internal_error"}`, código **não** é consumido, dispositivo não fica em memória e nenhum token é entregue.
- Códigos são **somente em memória**: reiniciar o gateway invalida códigos pendentes. Streams também são em memória; dispositivos não.

---

## 5. Encaminhamento ao PC

Fluxo de uma requisição `METHOD /v1/...` (Bearer do dispositivo):

1. Autentica o dispositivo (comparação timing-safe do SHA-256 do token contra todos os hashes; token inválido/ausente → `401 unauthorized` **antes** de qualquer fila).
2. Lê o corpo cru até `maxBodyBytes` (acima → `413 payload_too_large`; timeout → `408 request_timeout`; cliente sumiu → nada a responder).
3. Se o agente não está online → `503 {error:"O computador está offline…", code:"agent_offline"}`, sem enfileirar.
4. Enfileira `{id, method, path, headers, body}` com timeout total `forwardTimeoutMs` (95 s). `headers` = somente `content-type`, `accept` e `x-zerith-*` do pedido original. `body` = bytes UTF-8 crus como string (`""` se vazio). `path` preserva a query string original.
5. O comando é entregue no próximo poll (ou imediatamente se houver poll pendurado; vários comandos podem ir em lote).
6. `POST /agent/respond` casa pelo `id` e escreve a resposta HTTP ao cliente.

Estados e erros:

| Situação | Resultado ao cliente |
| --- | --- |
| Agente offline antes de enfileirar | `503 agent_offline` |
| Agente cai (presença expira) com comando na fila **ou** já entregue sem resposta | `502 agent_offline` (todos os pendentes) |
| PC não responde em `forwardTimeoutMs` (95 s) | `504 agent_timeout` |
| Cliente HTTP some **antes** da entrega (comando ainda na fila) | comando é cancelado e nunca chega ao PC; nada é respondido |
| Cliente HTTP some **depois** da entrega | comando permanece pendente até `respond` (resposta descartada) ou timeout/offline (órfão expira e é removido) |
| `respond` desconhecido/expirado/duplicado | `204` (idempotente) |
| Gateway encerrando (shutdown) | pedidos pendentes recebem `503 gateway_unavailable`; poll pendente recebe `200 {commands:[], serverTime}` |

- O gateway **não** injeta headers de dispositivo no comando; o PC confia na origem (o gateway já autenticou o dispositivo). `Authorization` do iPhone nunca é repassado.
- Respostas do PC podem ser qualquer status `200–599` (ex.: `201`, `202`, `204`, `404 not_found`, `409 {code:"turn_in_progress", activeTurnId}`); corpo e `code` são preservados. `Retry-After` do PC é repassado.
- O timeout de 95 s cobre fila + execução + retorno; um comando entregue ao PC pode ainda ser executado depois de um `504` (o app deve reconciliar via `GET /v1/turns/:id`/sessão). `respond` tardio → `204` e é ignorado.

---

## 6. Eventos e SSE

`GET /v1/turns/:turnId/events` (Bearer do dispositivo) → `200` com:

```text
Content-Type: text/event-stream; charset=utf-8
Cache-Control: no-cache
Connection: keep-alive
X-Accel-Buffering: no
Access-Control-Allow-Origin: * (+ demais cabeçalhos CORS)
```

Formato de cada evento (idêntico ao contrato):

```text
id: <seq inteiro, começa em 1 e é crescente por turno>
event: <type>
data: <JSON de data em uma linha>
<linha em branco>
```

Heartbeat: `: ping` a cada `sseHeartbeatMs` (15 s), somente enquanto houver cliente conectado; não cria evento nem consome `seq`. Não há comentário inicial.

### Parâmetros de replay

- `?after=<n>`: inteiro `>= 0`; ausente ou vazio = `0` (replay completo do buffer). Inválido (`abc`, `-1`, `1.5`, `1e2`, overflow) → `400 bad_request` JSON.
- `Last-Event-ID: <n>`: inteiro `>= 0` (espaços tolerados). **Precedência**: se o header for um inteiro válido, ele vence `?after=`; header inválido é ignorado e vale o `after`. Motivo: em reconexão automática o `EventSource` mantém a URL antiga (`after=0`, por exemplo) e envia o último id no header — usar o header evita replay duplicado.
- `after > último seq`: a conexão fica aberta esperando; eventos novos com `seq <= after` são ignorados e apenas `seq > after` são entregues.
- `after == último seq`: espera novos eventos.
- Stream inexistente (expirou, foi coletado ou o gateway reiniciou) → `404 {error, code:"stream_not_found"}` JSON (não SSE); o app então usa `GET /v1/turns/:id` e recarrega a sessão se o turno terminou.
- **Buraco de replay**: se o buffer foi truncado (`maxEventsPerStream`/`maxStreamBytes`) ou expirou e o `after` pedido é anterior ao primeiro evento disponível (`after < firstAvailableSeq - 1`), o gateway responde `404 stream_not_found` em vez de entregar eventos com lacuna silenciosa. `after == firstAvailableSeq - 1` é aceito (sem buraco).

### Ciclo de vida dos streams

- Stream nasce no primeiro `/agent/events` do `turnId`; `seq` é atribuído de forma síncrona e os listeners recebem na mesma ordem (ordem por turno preservada; vários iPhones recebem o mesmo fan-out).
- **Terminal** (`done`, `failed`, `cancelled`): depois de gravado, nenhum outro evento é aceito (`409`). O stream terminal é **retido para replay** até `streamTtlMs` (30 min desde o último evento = instante do terminal); depois o GC o remove. `GET` de replay continua funcionando durante a retenção.
- **Conexão após o terminal**: por padrão (`sseCloseOnTerminal: false`) o gateway **mantém a conexão SSE aberta** com heartbeats até o cliente fechar ou o GC do stream (o app fecha ao receber o terminal — alinhado com o cliente iOS). Com `sseCloseOnTerminal: true`, o gateway encerra a resposta (EOF) logo após entregar o terminal; replay de stream terminal entrega tudo e encerra; `after >= último seq` de stream terminal encerra sem eventos.
- **TTL**: `now - lastActivityAt > streamTtlMs`.
  - Stream **não-terminal com listener conectado** não é coletado (turno longo aguardando aprovação/pergunta continua vivo enquanto o app estiver conectado).
  - Stream não-terminal sem listener é coletado após o TTL → SSE passa a `404`.
  - Stream terminal é coletado após o TTL mesmo com listener (a conexão é encerrada) → SSE passa a `404`.
  - Ao coletar, um **tombstone** em memória guarda `lastSeq`/`terminal` por 24 h (até 4096 turnos): se o PC publicar eventos tardios de um turno cujo stream expirou, a numeração **continua** (ex.: último seq 3 → próximo 4) em vez de reiniciar em 1; `after` anterior ao histórico perdido → `404`; `after >= lastSeq` retoma nos novos eventos. Tombstone terminal → `409`.
- **Desconexão do cliente**: o listener é removido imediatamente (`res.on('close')`), sem vazar; eventos continuam sendo bufferizados para replay. Cliente lento além de `maxSsePendingBytes` é desconectado (reconecta e faz replay).
- **Limites de memória**: `maxEventsPerStream` (10000), `maxStreamBytes` (16 MiB), `maxStreams` (2000). Ao exceder `maxStreams`, o stream ocioso mais antigo (sem listeners) é despejado (vira tombstone); se não houver candidato, novo stream → `503 gateway_unavailable` com `Retry-After: 1`.
- O SSE é servido **exclusivamente pelo gateway**; `/v1/turns/:id/events` e `/agent/events` nunca são encaminhados ao PC.

---

## 7. Segurança, estado e logs

- **Tokens**: `agentToken` 32+ chars aleatórios (config/env); `deviceToken` = 32 bytes aleatórios (`crypto.randomBytes`) → base64url; código de pareamento 40 bits de entropia via `crypto.randomInt`. Comparação de segredos em tempo constante (`SHA-256` + `timingSafeEqual`); dispositivos comparam o digest do token com **todos** os hashes armazenados, sem saída antecipada.
- **Hash**: `state.json` guarda apenas `tokenHash = SHA-256(token)` (hex) e metadados; tokens e códigos nunca são persistidos. Códigos de pareamento existem só em memória.
- **`state.json`**: `{version:1, devices:[{id,name,platform,createdAt,lastSeenAt,tokenHash}]}`. Escrita atômica: arquivo temporário no mesmo diretório (`wx`, modo `0600`) → `fsync` → `rename` por cima → `chmod 0600` → `fsync` do diretório (POSIX). Escritas serializadas; pareamentos concorrentes não corrompem o arquivo. Diretório criado com `0700` se faltar. Permissão frouxa existente é corrigida para `0600` no carregamento (POSIX). `state.json` inválido/corrompido/versão desconhecida **aborta o start** com erro claro e **não sobrescreve** o arquivo (restaure backup ou mova-o para re-parear). O arquivo só é criado no primeiro pareamento bem-sucedido. `lastSeenAt` do dispositivo é atualizado em memória a cada uso autenticado e persistido com debounce (`statePersistDelayMs`, 3 s) e no shutdown limpo.
- **Logs**: JSON Lines em stdout (`ts` ISO, `level`, `event`, campos). Eventos principais: `gateway_started`, `gateway_stopping`, `gateway_stopped`, `state_loaded`, `tls_loaded`, `tls_reloaded`, `tls_reload_failed`, `pairing_code_created`, `pairing_code_evicted`, `pair_failed` (só motivo), `pair_success`, `pair_rate_limited`, `pair_rejected_device_limit`, `device_revoked`, `device_revoked_others`, `devices_listed`, `device_revoke_not_found`, `state_save_failed`, `agent_online`, `agent_offline`, `http_request` (método, pathname **sem query**, status, duração, IP, `aborted`), `forward_complete`, `forward_failed`, `command_cancelled`, `turn_terminal`, `sse_connected`, `sse_disconnected`, `stream_*`, `auth_failed`. Tokens e códigos **nunca** são passados ao logger; além disso o logger registra o `agentToken` e os códigos de pareamento ativos numa lista de redação e substitui qualquer ocorrência por `[REDACTED]` na linha serializada (defesa em profundidade). Nenhum corpo de requisição/resposta é logado. `Authorization` nunca é logado. Exceções inesperadas logam mensagem/stack (sem corpo). Revogações logam apenas **ids** (`actorDeviceId`, `deviceId`) e `count` — nunca tokens, hashes ou nomes.
- **Corpo**: limite `maxBodyBytes` (2 MiB) em todas as rotas; `Content-Length` declarado acima do limite é rejeitado antes de ler; chunked é contado e cortado ao exceder; `413 payload_too_large` com `Connection: close`. `bodyTimeoutMs` (30 s) para uploads lentos → `408 request_timeout`.
- **Cabeçalhos de segurança (v1.2)**: `X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`, `Referrer-Policy: no-referrer`, `Permissions-Policy: camera=(),microphone=(),geolocation=()` em todas as respostas; `Strict-Transport-Security: max-age=31536000` somente quando `publicUrl` é `https://` (inclusive no modo proxy atrás do Caddy: o header sai do gateway e o Caddy o repassa). `X-Request-Id` também é adicionado. Ver §3.
- **CORS**: `*` conforme o contrato (autenticação é Bearer, não cookies; não há `Allow-Credentials`). `Access-Control-Allow-Headers` inclui `Cache-Control` além de `Authorization, Content-Type, Last-Event-ID, Accept`. CORS e cabeçalhos de segurança continuam presentes em erros, `204`, respostas encaminhadas e SSE.
- **TLS nativo**: somente TLS 1.2+; certificado/chave validados com `tls.createSecureContext` no startup e em cada recarga; em falha de recarga o certificado anterior é mantido (conexões existentes não caem) e há retry automático; fingerprint SHA-256 (público) é logado. A chave privada nunca é logada.
- **Rate-limit**: apenas falhas de pareamento por IP (`§4`). `409 too_many_devices` não conta como falha. Requisições autenticadas não são limitadas por IP; limites de corpo/streams/comandos/dispositivos protegem recursos.
- **Gestão de dispositivos (v1.2)**: as rotas `/v1/devices*` são do gateway; toda operação é autenticada pelo Bearer do dispositivo atual e o ator nunca é inferido de query/headers/body. A lista nunca expõe hashes/tokens; a revogação remove o hash do `state.json` e invalida o token nas chamadas seguintes. Ver §3.3.
- **Boas práticas de deploy**: `stateFile` e `gateway.env` com `0600`; não versionar config real; expor publicamente só 443 (proxy) ou a porta TLS; manter o PC apenas com conexões de saída. `trustProxy` só atrás de proxy confiável.

---

## 8. Deploy

Há dois modos suportados. O código é o mesmo; muda quem termina o TLS.

### Modo A (recomendado no VPS): Caddy/nginx na frente, gateway em HTTP

O gateway escuta em `127.0.0.1:8443`/rede interna do Docker sem `tlsCert`/`tlsKey`; o proxy termina TLS em 443 e encaminha para o gateway. `publicUrl` é a URL https pública. **Ligue `trustProxy: true`** para o rate-limit usar o IP real do cliente (última entrada de `X-Forwarded-For`). O `X-Forwarded-For` do Caddy é confiável (ele define/reescreve o header por padrão).

Config do gateway nesse modo (exemplo; `agentToken` via env):

```json
{
  "bind": "0.0.0.0",
  "port": 8443,
  "publicUrl": "https://zerith.exemplo.com",
  "agentId": "pc-principal",
  "agentName": "PC-Marina",
  "stateFile": "/var/lib/zerith-gateway/state.json",
  "trustProxy": true,
  "maxAgentRespondBytes": 6291456,
  "pairTtlSeconds": 300,
  "maxBodyBytes": 2097152
}
```

- `bind: "0.0.0.0"` é o correto **dentro do container** (a porta só é alcançável pela rede do Docker; não publique a 8443 no host). Em instalação nativa atrás de proxy na mesma máquina, use `"bind": "127.0.0.1"` (o instalador faz isso).
- `agentName` é opcional: define o nome mostrado em `agent.name` enquanto o conector nunca conectou (com o agente offline, o pareamento mostraria `agentId` sem isso). Depois do primeiro poll vale o nome enviado pelo PC.
- `maxAgentRespondBytes`: o envelope de `POST /agent/respond` inclui a resposta do PC e conta contra o limite (2 MiB por padrão). Se o PC puder devolver, por exemplo, uma sessão com muitas mensagens (> ~2 MiB), aumente para `6291456` (6 MiB) ou mais. O PC local aceita até 4 MiB de corpo; o gateway repassa a resposta do PC sem truncar (só o envelope é limitado).
- `trustProxy: true` com `bind` não-loopback gera um warning informativo no log (`config_warning`); é esperado nesse modo.
- `tlsCert`/`tlsKey` ausentes + `publicUrl` https gera warning (`config_warning`) — esperado: o TLS é do proxy.

**Caddy** (v2; o SSE precisa de flush imediato):

```caddyfile
zerith.exemplo.com {
    # Caddy já define X-Forwarded-For/Proto para o upstream; não confie em XFF vindo do cliente.
    reverse_proxy zerith-gateway:8443 {
        flush_interval -1
    }
}
```

- `flush_interval -1` desliga o buffering da resposta (essencial para SSE/heartbeats; sem isso eventos podem ficar presos no proxy).
- O `X-Accel-Buffering: no` do gateway já cobre nginx; no nginx use `proxy_buffering off;` (ou `X-Accel-Buffering` respeitado), `proxy_read_timeout` >= 120 s (heartbeats a cada 15 s mantêm a conexão viva), e `proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;`.
- O gateway não usa `Host`/`X-Forwarded-Host` para montar URLs: `publicUrl` vem do config (sem risco de host header injection).
- No Docker, o gateway precisa estar na mesma rede do Caddy e ser referenciado pelo nome do container/serviço (`zerith-gateway:8443`). Exemplo de execução (adapte ao seu compose; não contém segredos — o token vem de arquivo/ambiente):

```bash
# /opt/zerith-gateway/app: copie gateway/ (zerith-gateway.mjs, src/, config.json, package.json)
docker run -d --name zerith-gateway --restart unless-stopped \
  --network caddy-net \
  -v /opt/zerith-gateway/app:/app:ro \
  -v zerith-gateway-state:/var/lib/zerith-gateway \
  -e ZERITH_GATEWAY_AGENT_TOKEN="$(cat /run/secrets/zerith-agent-token)" \
  node:20-alpine node /app/zerith-gateway.mjs --config /app/config.json

# healthcheck opcional (busybox wget do alpine):
#   --health-cmd "wget -qO- http://127.0.0.1:8443/healthz >/dev/null || exit 1" --health-interval 30s
```

- O volume do estado precisa ser gravável pelo processo (imagem `node:20-alpine` roda como root por padrão; se usar `--user`, ajuste o dono do volume). `stateFile` no config do container: `/var/lib/zerith-gateway/state.json`.
- **Checklist para o deploy atrás do Caddy**: `trustProxy: true`; `publicUrl` = URL https exata (sem barra final); sem `tlsCert`/`tlsKey`; `agentToken` no env igual ao `token` do PC (`mobile.toml`/`--token`); `flush_interval -1`; `maxAgentRespondBytes` se necessário; `agentName` opcional; 8443 não publicada no host/firewall; volume de estado persistente; `docker logs -f zerith-gateway` para os JSON Lines.
- Para atualizar o código: troque os arquivos montados e reinicie o container (`docker restart zerith-gateway`). Dispositivos e `state.json` sobrevivem; streams SSE e códigos pendentes se perdem (o app faz fallback via `GET /v1/turns/:id`). Reinício não é necessário para renovar certificado no modo proxy (o Caddy cuida disso).
- **Atualização para a v1.2.0 (dispositivos + cabeçalhos de segurança)**: nenhuma mudança de config é obrigatória — `maxDevices` tem default 32 e o HSTS passa a ser emitido automaticamente porque `publicUrl` já é `https://`. Basta atualizar `zerith-gateway.mjs` + `src/**` (e os testes/README, se copiados) e reiniciar o container. `/v1/devices*` passam a ser atendidas pelo gateway (antes cairiam no encaminhamento e o PC responderia 404); `/v1/me`, pareamento, SSE e CORS seguem iguais (o allow-headers agora inclui `Cache-Control`). O `state.json` existente é compatível sem migração (mesmo `version:1`). Confira no deploy: `curl -sI https://<host>/healthz` deve mostrar `strict-transport-security: max-age=31536000`, `x-frame-options: DENY`, `referrer-policy: no-referrer`, `permissions-policy` e `x-content-type-options: nosniff`; `GET /healthz` deve reportar `"version":"1.2.0"`. O Caddy repassa os headers do upstream por padrão; não os remova/substitua no proxy.

### Modo B: TLS nativo no gateway + systemd --user

Use quando não houver proxy reverso. `tlsCert`/`tlsKey` apontam para o `fullchain.pem`/`privkey.pem`; o gateway fala HTTPS direto (TLS 1.2+) e recarrega o par sozinho quando os arquivos mudam (`fs.watchFile` a cada `tlsReloadIntervalMs`) ou via `SIGHUP`/`systemctl --user reload`.

Passos (usuário sem privilégios, ex.: `zerith`; portas > 1024):

```bash
# 1) código
mkdir -p /opt/zerith-gateway && cp -r gateway/. /opt/zerith-gateway/
# 2) diretórios
mkdir -p ~/.config/zerith-gateway ~/.local/share/zerith-gateway/tls
chmod 700 ~/.config/zerith-gateway ~/.local/share/zerith-gateway
# 3) segredo do agente (não vai no config versionado); 0600
install -m 600 /dev/null ~/.config/zerith-gateway/gateway.env
printf 'ZERITH_GATEWAY_AGENT_TOKEN=%s\n' "$(openssl rand -hex 32)" > ~/.config/zerith-gateway/gateway.env
# 4) certificado/chave em ~/.local/share/zerith-gateway/tls/{fullchain.pem,privkey.pem}
#    (copie o par atual; o sync-cert.sh mantém atualizado depois)
# 5) config.json (0600): copie config.example.json e ajuste publicUrl, stateFile,
#    tlsCert, tlsKey, agentToken (pode deixar o placeholder: o env o substitui)
# 6) unidade systemd --user
mkdir -p ~/.config/systemd/user
cp /opt/zerith-gateway/deploy/zerith-gateway.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now zerith-gateway
loginctl enable-linger "$USER"        # opcional: sobe no boot sem login (pode exigir sudo)
journalctl --user -u zerith-gateway -f
```

- A unidade [`deploy/zerith-gateway.service`](deploy/zerith-gateway.service) usa `%h/zerith-gateway`, `%h/.config/zerith-gateway/config.json`, `EnvironmentFile=-%h/.config/zerith-gateway/gateway.env`, `ExecStart=/usr/bin/env node …`, `ExecReload=/bin/kill -HUP $MAINPID`, `KillSignal=SIGTERM`, `Restart=on-failure` e endurecimento básico (`NoNewPrivileges`, `PrivateTmp`, `ProtectSystem=full`…). Ajuste o caminho do `node` se usar nvm/fnm/volta. Se o seu systemd reclamar de `ProtectSystem`/`ProtectKernel*` em user unit, remova essas linhas (o instalador comenta isso no arquivo).
- [`deploy/install-vps.sh`](deploy/install-vps.sh) automatiza o acima (código, token aleatório em `gateway.env` sem exibi-lo, config, unidade, `--check`, `enable --now`). É **adaptável e opcional**; o lead pode revisar/rodar só partes. `sh deploy/install-vps.sh --help` lista as opções (`--mode proxy|native`, `--public-url`, `--port`, `--agent-id`, `--agent-name`, `--max-respond-bytes`, `--prefix`, `--state-dir`, `--config-dir`, `--force`, `--no-start`, `--linger`). Ele não usa root, não instala pacotes e não mexe no firewall. Em `--mode native` sem certificado válido o `--check` falha e o serviço **não** é iniciado (evita crash-loop); coloque o par e rode `systemctl --user enable --now zerith-gateway`.

#### Renovação de certificado (TLS nativo): `deploy/sync-cert.sh` + cron/certbot

[`deploy/sync-cert.sh`](deploy/sync-cert.sh) é um exemplo genérico sem segredos: copia `fullchain.pem`/`privkey.pem` de origem para `DEST_DIR` de forma atômica (temporário no mesmo diretório + `mv`; chave `0600`, cert `0644`), valida que são PEM antes de substituir, e então pede recarga (`SIGHUP` via `systemctl --user reload` ou `PID_FILE`). O gateway também detecta a mudança sozinho pelo watcher; o `SIGHUP` só acelera. Se nada mudou, sai `0` sem tocar nos arquivos (`QUIET=1` silencia o log). Nunca imprime o conteúdo da chave.

```bash
# Teste manual (origem = par atual; ex.: saída do certbot)
SRC_CERT=/etc/letsencrypt/live/gw.exemplo.com/fullchain.pem \
SRC_KEY=/etc/letsencrypt/live/gw.exemplo.com/privkey.pem \
DEST_DIR="$HOME/.local/share/zerith-gateway/tls" \
GATEWAY_UNIT=zerith-gateway \
RELOAD_MODE=auto \
sh /opt/zerith-gateway/deploy/sync-cert.sh
```

- `RELOAD_MODE=auto` tenta `PID_FILE` (se definido e vivo) e depois `systemctl --user reload "$GATEWAY_UNIT"`; se a unidade não estiver ativa, apenas registra que o watcher cuidará do próximo start. `systemd`/`pid`/`none` forçam o modo. `--help` documenta todas as variáveis (`SRC_CERT`, `SRC_KEY`, `DEST_DIR`, `DEST_CERT_NAME`, `DEST_KEY_NAME`, `RELOAD_MODE`, `GATEWAY_UNIT`, `PID_FILE`, `QUIET`).
- Como o certbot precisa de root para ler `/etc/letsencrypt/live`, o jeito mais simples é um **deploy hook** do certbot que roda o script (ou copia o par) e envia o SIGHUP. Exemplo de `/etc/letsencrypt/renewal-hooks/deploy/zerith-gateway.sh` (root), que copia para o usuário do gateway e recarrega a unidade dele:

```sh
#!/bin/sh
# certbot define RENEWED_LINEAGE; ajuste usuário/caminhos.
set -eu
DEST=/home/zerith/.local/share/zerith-gateway/tls
install -d -m 700 "$DEST"
install -m 600 "$RENEWED_LINEAGE/privkey.pem" "$DEST/privkey.pem.tmp"
mv -f "$DEST/privkey.pem.tmp" "$DEST/privkey.pem"
install -m 644 "$RENEWED_LINEAGE/fullchain.pem" "$DEST/fullchain.pem.tmp"
mv -f "$DEST/fullchain.pem.tmp" "$DEST/fullchain.pem"
# SIGHUP para o gateway (systemd user do usuário "zerith"):
su -s /bin/sh zerith -c 'XDG_RUNTIME_DIR=/run/user/$(id -u) systemctl --user reload zerith-gateway' || true
```

- Alternativa em **cron** (se você mesmo mantém o par em um diretório legível pelo usuário do gateway, ex.: sync de um volume/segredo):

```cron
# m h dom mon dow  comando (uma linha; log em ~/.local/state/zerith-gateway/cert-sync.log)
17 3 * * * SRC_CERT=/caminho/legivel/fullchain.pem SRC_KEY=/caminho/legivel/privkey.pem DEST_DIR=$HOME/.local/share/zerith-gateway/tls GATEWAY_UNIT=zerith-gateway RELOAD_MODE=auto QUIET=1 /home/zerith/zerith-gateway/deploy/sync-cert.sh >> $HOME/.local/state/zerith-gateway/cert-sync.log 2>&1
```

- O gateway valida o par antes de aplicar; se uma cópia chegar pela metade, mantém o certificado anterior, loga `tls_reload_failed` e tenta de novo a cada `tlsReloadIntervalMs`. Quando os dois arquivos ficam válidos, aplica (`tls_reloaded` com a nova fingerprint). Conexões TLS já abertas continuam com o certificado antigo até fecharem; novas conexões usam o novo.
- **Atenção**: `chmod 0600`/`0700` são aplicados de fato em Linux/POSIX. Em testes no Windows via Git Bash, o `stat` de outro processo pode não refletir o `chmod` emulado do MSYS; não é o caso da VPS.

### Firewall

- **Modo proxy**: libere apenas `443/tcp` (Caddy) e o SSH; a `8443` do gateway **não** deve ser publicada (`ufw deny 8443/tcp` / não usar `-p 8443:8443`; se precisar publicar para o Caddy do host, use `-p 127.0.0.1:8443:8443`). No provedor de nuvem, restrinja também pelo security group/firewall externo.
- **Modo nativo**: libere `8443/tcp` (ou a porta escolhida) além do SSH.
- O **PC não abre porta**: só faz HTTPS de saída para o gateway; o iPhone só faz HTTPS/SSE de saída. Não é necessário túnel/VPN/port-forward no PC.

```bash
# exemplo ufw (modo proxy)
sudo ufw allow 22/tcp
sudo ufw allow 443/tcp
sudo ufw deny 8443/tcp
sudo ufw enable
```

---

## 9. Testes

```bash
node --test gateway/test/          # ou: cd gateway && npm test  (npm é opcional)
```

- Runner: `node:test` nativo; `fetch` global; servidores em porta efêmera (`port: 0`) em `127.0.0.1`; diretórios temporários próprios; nenhum pacote externo. Node 20+ (executado no Node v26.14.0 local).
- Arquivos:
  - [`test/pairing.test.mjs`](test/pairing.test.mjs) — healthz/ping, pairing-codes (auth, formato, TTL, env/body vazio, agente online/offline), pareamento feliz (case-insensitive, sem hífen, `deepLink` fora do gateway), token só em hash, `state.json` 0600/sem temporários, `/v1/me`, código inválido/expirado/uso único, concorrência no mesmo código, rate-limit por IP (janela expira, `Retry-After`, `trustProxy`/XFF), 5 códigos ativos/evicção, sanitização de `deviceName`/`platform`, tokens aleatórios, **limite de 32 dispositivos** (33º → 409 `too_many_devices`, código preservado e liberado após revogar), `maxDevices` configurável + 409 não conta no rate-limit, limite atômico sob pareamentos concorrentes.
  - [`test/auth.test.mjs`](test/auth.test.mjs) — Bearer de dispositivo vs agente em todas as rotas, 401/405/404, rotas local-only não encaminhadas, CORS (OPTIONS com `Cache-Control` no allow-headers e erros) + cabeçalhos de segurança sem HSTS em `http`, limites de corpo (no limite, acima com Content-Length e chunked, 2 MiB default, `maxAgentRespondBytes`), logs sem segredos em `debug`.
  - [`test/devices.test.mjs`](test/devices.test.mjs) — `GET /v1/devices` (shape sem hashes, atual primeiro, demais por `lastSeenAt` desc, atualização de `lastSeenAt`, auth, não encaminhado), `DELETE /v1/devices/:id` (revogar outro, auto-revogação com token morrendo, 404, ator sempre = Bearer mesmo com query/headers/body forjados, estado/lista/log `device_revoked`), `POST /v1/devices/revoke-others` (count, idempotência, só o atual permanece, log), namespace `/v1/devices` (405/404, nada encaminhado), persistência entre reinícios + `lastSeenAt` gravado, revogações concorrentes, falha de disco com rollback + 500 + retry, e **cabeçalhos de segurança em todas as respostas** (health, erros, OPTIONS, 204, pareamento, agente, encaminhadas 200/204/409 com headers hostis do PC descartados, SSE 200/400/404, 413, `clientError` cru) + **HSTS** só com `publicUrl` https (incluindo proxy HTTPS→HTTP e `clientError`).
  - [`test/agent.test.mjs`](test/agent.test.mjs) — long-poll (`waitMs`, clamp, imediato, validação), presença e metadados do agente, encaminhamento (método/path+query/body UTF-8/headers seletivos), concorrência multi-iPhone com respostas fora de ordem, fila em lote, poll acordado por comando, offline 503, agente cai no meio 502 (entregue e na fila), timeout 504 + respond tardio, cancelamento quando o cliente some antes da entrega, descarte/órfão após entrega, reconexão sem quedas de presença, `respond` (204 idempotente, validações, allowlist de headers/status/body, 204/409 do PC), presença via respond/events vs pairing-codes, fluxo realista bootstrap/sessão/turno.
  - [`test/sse.test.mjs`](test/sse.test.mjs) — replay completo e formato, `after`/`Last-Event-ID` (precedência e inválidos), `after` futuro, 404 `stream_not_found`, fan-out multi-dispositivo/conexões e isolamento entre turnos, heartbeat, terminal (`done`/`failed`/`cancelled`) + 409 pós-terminal + retenção/replay + GC, `sseCloseOnTerminal`, desconexão/limpeza de listeners + reconexão com replay, truncamento por `maxEventsPerStream`/`maxStreamBytes` + gap 404, TTL com listener vivo/GC/tombstone, `maxStreams` (503/despejo), validação de `/agent/events`, ordem (40 sequenciais + 20 concorrentes).
  - [`test/persistence.test.mjs`](test/persistence.test.mjs) — dispositivos sobrevivem a reinício (tokens, metadados), códigos/streams/presença não, estado atômico sob 12 pareamentos concorrentes com leitor concorrente, `state.json` corrompido/versão errada não é sobrescrito, permissão frouxa → 0600 (POSIX; skip no Windows), falha de gravação no pareamento devolve código e não entrega token.
  - [`test/tls.test.mjs`](test/tls.test.mjs) — HTTPS com certificado configurado (health/pair/me + HSTS/cabeçalhos de segurança no TLS nativo), recarga automática ao trocar os arquivos (nova conexão pega cert B; keep-alive antigo continua), recarga inválida mantém cert anterior e recupera sozinha, `reloadTls` manual (equivalente a SIGHUP), erros de startup (par não correspondente, arquivo ausente, lixo).
  - [`test/config.test.mjs`](test/config.test.mjs) — exemplo, placeholder, env/arquivo, precedência, todas as validações, caminhos relativos, defaults, warnings, `--redact`.
  - [`test/cli.test.mjs`](test/cli.test.mjs) — `--version`/`--help`/erros de uso, `--check` (TLS/state/token redigido), processo CLI real subindo com `--config`, fluxo health/pair/me/503 offline/poll, logs JSON sem segredos, SIGTERM (shutdown limpo: exit 0 + `gateway_stopped` + estado persistido no POSIX), `startup_failed` com porta ocupada, config inválida.
- **Certificados de teste**: `tls.test.mjs` gera dois pares autoassinados descartáveis em `os.tmpdir()` no início da execução, usando o CLI `openssl` (RSA 2048, 10 anos, CN `zerith-gateway-test-a/b`, SAN `localhost`/`127.0.0.1`). Nenhuma chave privada é versionada no repositório. O `openssl` é procurado em `OPENSSL_BIN`, `PATH` e caminhos comuns (inclusive o `openssl.exe` do Git for Windows); se não existir, os 5 testes de TLS são marcados como `skipped` e o restante roda normalmente (o `node:20-alpine` "pelado" pode não ter o CLI `openssl`; em Ubuntu/Debian e no Git for Windows ele existe).
- Resultado da última execução local (Windows, Node v26.14.0, `node --test gateway/test/`):

```text
ℹ tests 90
ℹ pass 89
ℹ fail 0
ℹ cancelled 0
ℹ skipped 1      (teste de permissão POSIX 0600 — não se aplica ao Windows; +5 TLS se faltar openssl)
ℹ todo 0
ℹ duration_ms ~18000
```

  (No Linux/VPS com `openssl` instalado o teste de permissão POSIX roda e a contagem fica 90/90; sem o CLI `openssl`, os 5 testes de TLS são skipped — 84 passando no Windows / 85 no Linux — sem falhas.) O número pode variar ao adicionar testes; o importante é `fail 0`.
- `deploy/sync-cert.sh` e `deploy/install-vps.sh` foram validados com `bash -n` e exercitados em Git Bash (cópia/renovação idempotente, SIGHUP via PID real, rejeição de origem inválida, instalação em `HOME` temporário com `--no-start`). O `systemctl --user` em si só roda em Linux.

---

## 10. Decisões de compatibilidade (ambiguidades do contrato)

Resumo do que foi decidido onde o contrato não fecha o detalhe (tudo compatível com o cliente iOS e o conector Rust, alinhado por mensagem com os dois):

1. **Tempos**: `time`, `serverTime`, `expiresAt`, `createdAt`, `lastSeenAt`, `startedAt` em **epoch ms** (number). `expiresIn`/`pairTtlSeconds` em **segundos** (300). `ts` dos logs é ISO-8601 UTC.
2. **`agent.online`/`lastSeenAt`**: presença vem de `poll`/`respond`/`events`; `pairing-codes` não altera. Antes do primeiro poll: `name = agentName || agentId`, `platform = ""`, `version = ""`, `lastSeenAt = null`.
3. **Pareamento**: 10 falhas → 401/410; a 11ª tentativa na janela → 429. Sucesso não zera o contador. Código expirado ainda responde 410 por 10 min. 6º código ativo evicta o mais antigo. `deviceName` vazio → `"Dispositivo"`; `platform` inválida → `"ios"`. Código com `code` ausente/não-string → 400 (não conta falha).
4. **Auth**: erros de Bearer inválido/ausente usam `401 {code:"unauthorized"}` (não há código específico no contrato; o app mapeia 401 para sessão expirada). `pair_*` só no pareamento.
5. **Evento após terminal**: `409 {code:"turn_already_terminal"}`, sem gravar nem consumir `seq`. O conector trata 409 como "já finalizado".
6. **SSE**: `Last-Event-ID` válido tem precedência sobre `?after=`. `after` inválido → 400. `after > último seq` espera e ignora `seq <= after`. Stream inexistente **ou** histórico indisponível (buraco por truncamento/expiração) → `404 stream_not_found`. Conexão permanece aberta após terminal por padrão (`sseCloseOnTerminal: true` disponível para clientes que dependem de EOF). Heartbeat é exatamente `: ping`.
7. **Timeout de encaminhamento**: `504 {code:"agent_timeout"}` (não há código no contrato; `agent_offline` fica para 503/502). Queda do agente no meio → `502 agent_offline` (inclusive para comandos ainda na fila que já tinham sido aceitos). Shutdown → `503 gateway_unavailable`.
8. **Respond**: `id` desconhecido → 204 mesmo com `status` fora da faixa; `id` conhecido + `status` inválido → 400 mantendo pendente. `status` 200–599. `body` não-string é serializado como JSON. `headers` do PC por allowlist; `content-length` recalculado.
9. **`/v1/health` e `/v1/pairing`**: bloqueadas no gateway com 404, nunca encaminhadas.
10. **Métodos**: `OPTIONS` sempre 204 no gateway; `GET`/`POST`/`PATCH`/`DELETE`/`PUT`/`HEAD` em `/v1/*` são encaminhados como vieram. `/v1/turns/:id/events` só é interceptada em `GET`.
11. **Códigos extras** (fora da lista "usada pelo app"): `unauthorized` (401), `payload_too_large` (413), `request_timeout` (408), `method_not_allowed` (405), `internal_error` (500), `turn_already_terminal` (409), `agent_timeout` (504). Todos com `error` em pt-BR.
12. **`maxAgentRespondBytes`**: o limite de 2 MiB do contrato vale para todo corpo JSON recebido; `respond` tem limite próprio (default = `maxBodyBytes`) porque carrega a resposta do PC no envelope. O gateway não trunca respostas.
13. **Extensões de config** (`trustProxy`, `sseCloseOnTerminal`, `maxAgentRespondBytes`, `agentName`, `maxDevices`, tunables de TTL/heartbeat/limites): opcionais e retrocompatíveis; nenhum campo novo é obrigatório.

Itens da **v1.2** ([`docs/mobile-extensions.md`](../docs/mobile-extensions.md) §"Gateway — dispositivos pareados"):

14. **Ator das rotas de dispositivos**: é sempre o dispositivo do Bearer. Qualquer dispositivo pareado pode revogar outro ou a si mesmo; `revokedCurrent` é `true` somente quando `:id` é o próprio ator. Query (`?current=true`), headers (`X-Device-Id`, `X-Zerith-Device-Id`) e body com "outro dispositivo" são ignorados. Token já revogado → `401` (não age). `DELETE` de id desconhecido → `404 not_found` sem alterar o estado. `revoke-others` ignora body/headers e mantém somente o atual.
15. **Revogação é persistida antes do 200**: a remoção é síncrona em memória e a gravação atômica é aguardada; falha de disco → rollback em memória (nada muda), log `state_save_failed` e `500 internal_error` (o cliente pode repetir). O token do revogado passa a falhar já na chamada seguinte; SSE/requisições já abertas não são interrompidas (a auth ocorre na abertura) — apenas novas chamadas recebem `401`.
16. **Limite de 32 dispositivos** (`maxDevices`, default 32): a checagem vem depois de validar formato/expiração do código e antes de consumi-lo; com o limite cheio, `POST /v1/pair` com código válido → `409 too_many_devices`, **sem consumir o código**, sem alterar o estado e **sem contar** como falha de rate-limit. A checagem é refeita de forma síncrona/atômica no `DeviceStore.addDevice`: pareamentos concorrentes nunca passam do limite; os que recebem 409 mantêm o código utilizável e podem parear depois que uma vaga for liberada (dentro do TTL). `maxDevices` configurável (mínimo 1).
17. **Listagem**: `{devices, currentDeviceId}`; cada item `{id,name,platform,createdAt,lastSeenAt,current}` (sem `tokenHash`/token). Ordem: atual primeiro, depois `lastSeenAt` desc; empate → `createdAt` desc, `id` asc. `lastSeenAt` do atual é atualizado pela própria chamada (em memória; persistência debounced e flush no shutdown).
18. **Namespace `/v1/devices` é do gateway**: `GET /v1/devices`, `POST /v1/devices/revoke-others` e `DELETE /v1/devices/:id`; outros métodos → `405` com `Allow` (`GET`/`POST`/`DELETE` respectivamente); `/v1/devices/`, `/v1/devices/a/b` e `/v1/devices/:id` em métodos errados não são encaminhados. `OPTIONS` global continua `204` sem auth. Só caminhos fora do namespace (ex.: `/v1/devicesx`) seguem o encaminhamento genérico.
19. **Cabeçalhos de segurança**: `X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`, `Referrer-Policy: no-referrer`, `Permissions-Policy: camera=(),microphone=(),geolocation=()` em todas as respostas; `Strict-Transport-Security: max-age=31536000` somente quando `publicUrl` é `https://` (inclusive atrás de proxy TLS). Aplicados via `setHeader` antes do roteamento (mesclados ao `writeHead`), então valem para JSON, erros, `204`/OPTIONS, respostas do PC, SSE e para a resposta crua `400` de `clientError`. A allowlist do PC não inclui esses headers: o PC não consegue sobrescrevê-los. `CORS` permanece `Access-Control-Allow-Origin: *` (Bearer, sem cookies/credenciais ambientais; sem `Allow-Credentials`), com `Cache-Control` em `Access-Control-Allow-Headers`.
20. **Versão**: gateway `1.2.0` (`/healthz`, `/v1/ping`, `/v1/me` → `gateway.version`, `--version`, `package.json`). Sem mudança de formato nas rotas existentes (`/v1/me`, pareamento, SSE, encaminhamento, CORS).

---

## 11. Troubleshooting

| Sintoma | Causa provável / ação |
| --- | --- |
| `config_error` no start/`--check` | JSON inválido, `publicUrl` sem esquema, `agentToken` curto/placeholder, `tlsCert` sem `tlsKey`. Rode `--check`; a mensagem não ecoa segredos. |
| `startup_failed … não foi possível ouvir` | Porta ocupada ou `bind` inválido. `ss -ltnp \| grep 8443`; troque `port`/`bind`. |
| `/v1/ping` com `agentOnline:false` / `503 agent_offline` | `zerith mobile serve` não está rodando ou o conector não está alcançando o gateway (token/URL errados no PC, firewall de saída, DNS, TLS do proxy). Veja os logs do gateway por `agent_online`/`agent_offline`/`auth_failed` (escopo `agent`). |
| `401 unauthorized` em `/agent/*` | `agentToken` do gateway ≠ `token` do PC (`mobile.toml`/`--token`/`ZERITH_MOBILE_TOKEN`). Regenerar exige atualizar os dois lados e reiniciar. |
| `401 unauthorized` em `/v1/me`, `/v1/sessions`, SSE | `deviceToken` inválido/perdido ou `state.json` foi apagado/restaurado. Re-pareie o app. |
| `503 agent_offline` imediato | Nenhum poll/contato recente. O agente é considerado offline após `agentPresenceTtlMs` (45 s) sem contato. |
| `502 agent_offline` no meio de um pedido | O conector caiu/reconectou e a presença expirou antes de responder. O app deve tentar de novo; o comando pode ou não ter sido executado (reconcilie via `GET /v1/turns/:id`). |
| `504 agent_timeout` | PC não respondeu em 95 s (fila + execução). Verifique carga/erros do PC; o app pode consultar o estado do turno. |
| `429 rate_limited` no pareamento | 10+ falhas de pareamento na janela de 60 s. Espere o `Retry-After`. Atrás de proxy, se **todos** os apps compartilham o mesmo bloqueio, falta `trustProxy: true` (sem isso o IP visto é o do proxy). |
| `410 pair_expired` / `401 pair_invalid` | Código expirou (> 5 min), já foi usado, foi evictado (mais de 5 ativos) ou digitado errado. Gere outro no PC. |
| `409 too_many_devices` no pareamento | Já existem `maxDevices` (32) dispositivos pareados. Revogue algum em `DELETE /v1/devices/:id` ou `POST /v1/devices/revoke-others` (abaixo em "Dispositivos") e repita o pareamento: o mesmo código continua válido dentro do TTL (o 409 não consome o código nem conta no rate-limit). |
| `404 not_found` em `DELETE /v1/devices/:id` | Id desconhecido ou já revogado. Consulte `GET /v1/devices` para ver os ids atuais. A revogação é idempotente na prática (repetir dá 404, não erro de servidor). |
| `401` logo após revogar um dispositivo | Esperado: o token revogado deixa de valer nas próximas chamadas (inclusive `/v1/me`/SSE). Re-pareie o aparelho. Conexões SSE/requisições já abertas antes da revogação não são interrompidas. |
| `405` em `/v1/devices*` | Namespace do gateway: `POST/PUT /v1/devices` → `Allow: GET`; `GET/DELETE /v1/devices/revoke-others` → `Allow: POST`; `GET/PUT/POST /v1/devices/:id` → `Allow: DELETE`. `GET /v1/devices/x/y` e `/v1/devices/` → `404`. Nada disso é encaminhado ao PC. |
| `Strict-Transport-Security` ausente | Esperado quando `publicUrl` é `http://` (dev/testes). Em produção use `publicUrl` https (proxy ou TLS nativo): o HSTS só é enviado nesse caso, em todas as respostas. Atrás do Caddy, o header vem do gateway e é repassado; não o remova no proxy. |
| `500 internal_error` ao revogar | Falha ao gravar `state.json` (permissão/disco): a revogação foi revertida em memória (nada mudou) e o token segue válido; o erro é logado como `state_save_failed`. Corrija o acesso ao diretório do `stateFile` e repita. |
| `404 stream_not_found` na SSE | Stream expirou (TTL 30 min), o gateway reiniciou, o turno nunca teve evento ou o `after` pedido é anterior ao buffer disponível. O app chama `GET /v1/turns/:id` e recarrega a sessão; se o turno ainda roda, faz polling do estado. |
| `409 turn_already_terminal` ao publicar evento | O turno já recebeu `done`/`failed`/`cancelled`; o conector deve parar de publicar naquele `turnId`. |
| `413 payload_too_large` | Corpo acima de `maxBodyBytes` (2 MiB) ou envelope de `respond` acima de `maxAgentRespondBytes`. Para respostas grandes do PC, aumente `maxAgentRespondBytes`; para entradas grandes, o app/PC deve respeitar o limite. |
| SSE sem eventos ao vivo ou heartbeats atrasados | Buffering no proxy: Caddy `flush_interval -1`; nginx `proxy_buffering off` e `X-Accel-Buffering: no` (o gateway já envia) / `proxy_read_timeout` maior que 15 s. |
| SSE reconecta e duplica eventos | Cliente deve enviar `Last-Event-ID` ou `?after=<último seq recebido>`; o gateway usa o header com precedência. |
| `tls_reload_failed` no log | Arquivos de cert/chave inválidos, não correspondentes ou lidos pela metade durante a cópia. O gateway mantém o certificado anterior e tenta de novo a cada `tlsReloadIntervalMs`. Verifique `openssl x509 -noout -modulus -in fullchain.pem \| openssl md5` vs `openssl rsa -noout -modulus -in privkey.pem \| openssl md5` (ou `openssl pkey`) e o log `tls_reloaded` com a fingerprint. `systemctl --user reload zerith-gateway` força uma tentativa. |
| `tls_reload_unchanged` / nada acontece ao trocar cert | Você está no modo proxy (sem `tlsCert`/`tlsKey`): o TLS é do Caddy/nginx; o gateway não lê certificados. No modo nativo, confirme os caminhos do config e o watcher (`tls_watch_started`). |
| Gateway não inicia após queda de energia | `state.json` corrompido → erro `state: …`; o arquivo não é sobrescrito. Restaure backup ou mova-o para re-parear. `state.json` ausente é normal (zero dispositivos). |
| `state_permissions_hardened` / `EACCES` no estado | O diretório do `stateFile` precisa ser gravável pelo usuário do serviço; o gateway cria com `0700` e corrige `state.json` para `0600`. Em Docker, ajuste o dono do volume se usar `--user`. |
| Logs sem detalhes | `logLevel` default `info`; use `debug` (ou `ZERITH_GATEWAY_LOG_LEVEL=debug`) e correlacione por `requestId`/`commandId`/`turnId`. Nunca há tokens/códigos nos logs. |
| App não pareia pelo QR/URL | `gatewayUrl`/`publicUrl` precisa ser exatamente a URL alcançável pelo iPhone (https, sem barra final). O `deepLink`/QR são montados pelo PC; o gateway só devolve `gatewayUrl`. |

---

## 12. Estrutura de arquivos

```text
gateway/
├── zerith-gateway.mjs          # entrypoint CLI (--config, --check, --help, --version; sinais)
├── package.json                # metadados; scripts start/test (sem dependências)
├── config.example.json         # exemplo comentado por docs (JSON puro) — token é placeholder
├── .gitignore                  # ignora config/estado/segredos/chaves locais
├── README.md
├── src/
│   ├── version.mjs             # SERVICE, VERSION, PROTOCOL
│   ├── logger.mjs              # JSON Lines + redação de segredos
│   ├── util.mjs                # tokens, SHA-256, timing-safe, códigos, sanitização, IP
│   ├── http.mjs                # CORS, cabeçalhos de segurança (+HSTS), sendJson/sendEmpty, readBody (limite+timeout)
│   ├── config.mjs              # load/normalize/validate, redactConfigSummary, maxDevices
│   ├── store.mjs               # DeviceStore, state.json atômico 0600, validação, add/remove/revoke-others/listPublicDevices, TooManyDevicesError
│   ├── streams.mjs             # StreamHub: buffer por turno, replay, fan-out, TTL/GC, tombstones
│   └── gateway.mjs             # Gateway: rotas (inclui /v1/devices*), pareamento+limite, presença/long-poll, forward, SSE, TLS reload, headers de segurança
├── deploy/
│   ├── zerith-gateway.service  # systemd --user
│   ├── sync-cert.sh            # cópia atômica de cert/chave + SIGHUP (genérico, sem segredos)
│   └── install-vps.sh          # instalador adaptável (proxy|native; systemd --user)
└── test/
    ├── helpers.mjs             # setup de gateway, HTTP, SSE reader, MockAgent (não é teste)
    └── *.test.mjs              # pairing, auth, devices, agent, sse, persistence, tls, config, cli
                                # (tls.test.mjs gera os certificados de teste com openssl em os.tmpdir())
```

Operação: **uma instância** do gateway (estado de streams/códigos/fila é em memória; não há coordenação entre réplicas). Reinícios derrubam SSE/polls; o app reconecta e usa `GET /v1/turns/:id` como fallback. Backup: copie `state.json` (contém só hashes; perdê-lo exige re-parear os dispositivos).
