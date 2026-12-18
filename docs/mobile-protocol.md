# Zerith Mobile — contrato da API e do relay

Este documento é a fonte única para o app iOS (`apps/ios/web` + `apps/ios/Zerith`),
o backend do PC (`crates/zerith-mobile`) e o gateway de nuvem (`gateway/`).
Qualquer mudança de campo precisa ser refletida aqui e nos três lados.

## Visão geral

```text
iPhone (WKWebView + SwiftUI)
   │  HTTPS + SSE  (Bearer do dispositivo)
   ▼
gateway na VPS  ── estado: dispositivos (hash), streams SSE em memória
   ▲
   │  HTTPS de saída (long-poll + POST de respostas/eventos; Bearer do agente)
   │  Nenhuma porta aberta no PC.
PC (zerith mobile serve)
   ├── API local 127.0.0.1:8787  (mesmas rotas /v1/*, sem auth, só loopback;
   │     recusa Origin/Sec-Fetch-Site de navegador e Host não-loopback)
   └── runtime do Zerith (sessões SQLite, providers, ferramentas, memória)
```

- O PC **só faz requisições de saída** para o gateway: `POST /agent/poll`
  (long-poll de até 25 s), `POST /agent/respond` e `POST /agent/events`.
- O gateway **não abre bancos nem arquivos do PC**. Ele encaminha comandos
  (`id`, `method`, `path`, `headers`, `body`) e devolve a resposta do PC.
- Eventos de turno vão do PC para o gateway por `POST /agent/events`; o gateway
  guarda um buffer por `turnId` (últimos eventos, TTL 30 min) e serve SSE aos
  iPhones, inclusive com replay por `after`/`Last-Event-ID`.
- Tudo é JSON UTF-8 em **camelCase**, exceto os payloads de ferramenta que são
  repassados como o runtime os produziu.

## Autenticação

| Ator | Como autentica |
| --- | --- |
| PC / agente | `Authorization: Bearer <agentToken>` nas rotas `/agent/*` e `POST /v1/pairing-codes`. O gateway guarda só o hash SHA-256 do token. |
| iPhone / dispositivo | `Authorization: Bearer <deviceToken>` em todas as rotas `/v1/*`, exceto `GET /v1/ping` e `POST /v1/pair`. O gateway guarda só o hash SHA-256 e metadados do dispositivo. |
| API local do PC | Sem auth; **obrigatoriamente** bind em `127.0.0.1`/`::1`. Não é um endpoint CORS: nada de `Access-Control-*`; `Host` precisa ser loopback (`127.0.0.1`, `localhost`, `[::1]`) e qualquer `Origin` de navegador ou `Sec-Fetch-Site` fora de `none`/`same-origin` → `403 {code:"forbidden"}`. |

Erros são JSON `{"error":"texto legível em pt-BR","code":"snake_case"}`.
Códigos usados pelo app: `agent_offline` (503), `pair_invalid` (401),
`pair_expired` (410), `rate_limited` (429), `turn_in_progress` (409),
`stream_not_found` (404), `not_found` (404), `bad_request` (400),
`forbidden` (403, só na API local), `gateway_unavailable` (502/503).

## Pareamento

1. O CLI no PC chama `POST /v1/pairing` na API local. O backend chama
   `POST /v1/pairing-codes` no gateway com o token do agente e recebe
   `{code, expiresAt, expiresIn, gatewayUrl}`.
2. O backend monta o deep link
   `zerith://pair?d=<base64url sem padding de {"v":1,"url":gatewayUrl,"code":code}>`
   e devolve `{code, expiresAt, expiresIn, gatewayUrl, deepLink}`.
3. O CLI imprime o deep link e um QR ASCII (e o código formatado `ABCD-EFGH`).
4. No app: câmera nativa lê o QR (`zerith://...`) ou o usuário digita
   URL + código. O app chama `POST /v1/pair` no gateway:
   `{code:"ABCD-EFGH", deviceName:"iPhone de Marina", platform:"ios"}`.
5. Gateway responde `200 {deviceToken, device:{id,name,platform,createdAt},
   agent:{id,name,platform,version,online}, gateway:{url}}`.
   O app guarda `deviceToken`, URL e metadados no Keychain (via bridge nativo).

Código de pareamento: 8 caracteres do alfabeto `ABCDEFGHJKLMNPQRSTUVWXYZ23456789`
(sem I/O/0/1), exibido `XXXX-XXXX`, válido por 5 minutos, uso único, até 5
códigos ativos por agente. Tentativas inválidas: limite por IP (10/min → 429).
`POST /v1/pair` aceita o código com ou sem hífen/espaços, case-insensitive.

### Rotas do gateway

- `GET /healthz` → `{ok:true, service:"zerith-gateway", version, time}` (público).
- `GET /v1/ping` → `{ok:true, service:"zerith-gateway", version, protocol:1,
  time, agentOnline:boolean}` (público; não revela nome do agente).
- `POST /v1/pair` — ver acima.
- `POST /v1/pairing-codes` (Bearer do agente) → `200 {code, expiresAt,
  expiresIn:300, gatewayUrl}`.
- `GET /v1/me` (Bearer do dispositivo) → `{device:{id,name,platform,createdAt},
  agent:{id,name,platform,version,online,lastSeenAt}, gateway:{url,version,time}}`.
- `GET /v1/turns/:turnId/events?after=<seq>` (Bearer do dispositivo; aceita
  `Last-Event-ID`) → SSE servido pelo gateway; ver §Eventos.
- `POST /agent/poll` (Bearer do agente) body `{agent:{name,platform,version},
  waitMs?:25000}` → segura até haver comando ou `waitMs`; responde
  `{commands:[{id,method,path,headers,body}], serverTime}`. `path` inclui query
  string e começa com `/v1/`. `body` é string UTF-8 (ou `""`). `headers` traz
  apenas `content-type`, `accept` e `x-zerith-*`; nunca o token do dispositivo.
- `POST /agent/respond` (Bearer do agente) `{id,status,headers?,body}` →
  `204`; o gateway entrega ao handler HTTP que aguardava. Se o cliente HTTP
  sumiu, ignora. Resposta desconhecida → `204` (idempotente).
- `POST /agent/events` (Bearer do agente) `{turnId,type,data}` → `202
  {ok:true, seq}`. O gateway atribui `seq` crescente por stream.
- `OPTIONS *` → `204` com CORS (`Access-Control-Allow-Origin: *`,
  `Access-Control-Allow-Headers: Authorization, Content-Type, Last-Event-ID,
  Accept, Cache-Control`, `Access-Control-Allow-Methods: GET,POST,PATCH,DELETE,OPTIONS`,
  `Access-Control-Expose-Headers: Content-Type`). Respostas incluem CORS.
  (Só o gateway é CORS: o app nativo roda em `zerithapp://localhost` e a
  autenticação é Bearer, sem cookies. A API local do PC, sem autenticação,
  não responde CORS e recusa `Origin` de navegador — ver tabela de autenticação.)

O gateway encaminha ao PC todas as outras rotas `/v1/*` (exceto as acima),
com timeout de 95 s. Sem agente online → `503 {error:"Computador offline…",
code:"agent_offline"}`. Se o agente cair no meio → `502 {code:"agent_offline"}`.

## API do PC (local e encaminhada pelo gateway)

### `GET /v1/health`
`200 {ok:true, name:"Zerith", version, protocol:1, time, hostname, os, workspace}`
(rota local; o gateway não a encaminha — use `/v1/me`).

### `GET /v1/bootstrap`
```json
{
  "server": {"name":"Zerith","version":"0.4.99","hostname":"PC-JOAO","os":"windows","arch":"x86_64"},
  "agent": {"name":"PC-Marina","workspace":"C:\\NOC\\runbooks"},
  "defaultWorkspace": "C:\\NOC\\runbooks",
  "workspaces": [{"path":"C:\\NOC\\runbooks","name":"zerith"}, "... até 8 recentes"],
  "models": [{"id":"claude:claude-opus-5-5","label":"Claude Opus 5.5","provider":"Anthropic","accountId":"claude","isDefault":true}],
  "defaultModel": "claude:claude-opus-5-5",
  "capabilities": {"tools":true,"approvals":true,"questions":true,"steer":true,"attachments":false}
}
```
`models` é montado a partir das contas habilitadas + `routing.main_model` +
combos; `id` é o valor aceito em `POST /v1/sessions/:id/turns {model}`. Pode
haver múltiplas entradas com `id` igual ao modelo padrão; o default vem
primeiro. Nunca inclua chaves, tokens ou caminhos de segredos.

### `GET /v1/sessions?limit=50&offset=0&query=`
`200 {sessions:[SessionSummary], total:number}`; ordenado por `updatedAt` desc.
Sessões `source:"subagent"` são omitidas. `query` filtra título/último texto
(case-insensitive; vazio = todas).

`SessionSummary`:
```json
{"id":"…","title":"…","source":"native","createdAt":1797537573211,
 "updatedAt":1797537573211,"archived":false,"model":"claude:claude-opus-5-5",
 "provider":"anthropic","workspace":"C:\\NOC\\runbooks",
 "preview":"último trecho da última mensagem (até 160 chars)",
 "messageCount":12,"running":false}
```
`running` é true se há turno ativo naquela sessão.

### `POST /v1/sessions`
Body `{title?:"Nova conversa", workspace?:"<path>", model?:"<id>"}`. Cria sessão
nativa (`source:"native"`), grava workspace/model quando dados. `workspace` deve
ser um diretório existente; caso contrário `400 bad_request`. Sem workspace usa
o padrão do backend. Resposta `201 {session: SessionSummary}`.

### `GET /v1/sessions/:id?limit=200`
`200 {session: SessionSummary, messages:[MessageView]}`. `messages` em ordem
cronológica. `MessageView`:
```json
{"id":123,"role":"user|assistant|tool|system","content":"…",
 "createdAt":1797537573211,"reasoning":null,"toolName":null,
 "toolCalls":null,"tokenCount":null}
```
O app renderiza `user` e `assistant`; `tool`/`system` podem ser ignorados.
Sessão inexistente → `404 not_found`.

### `PATCH /v1/sessions/:id`
Body `{title?, model?}` (campos presentes e não vazios são aplicados) →
`200 {session: SessionSummary}`. Título com até 120 chars (trim).

### `DELETE /v1/sessions/:id`
Remove a sessão e suas mensagens → `200 {ok:true}`. Turno ativo → `409
turn_in_progress`. O app só oferece isso com confirmação.

### `POST /v1/sessions/:id/turns`
Body `{text:"…", model?:"<id>", mode?:"default"|"acceptEdits"|"plan"|"bypass",
reasoningEffort?:"low"|"medium"|"high"}`.
- `text` obrigatório, não vazio após trim, até 100 000 chars.
- Um turno ativo por sessão. Se já houver → `409 {error, code:"turn_in_progress",
  activeTurnId}`.
- `mode` ausente usa o modo das permissões configuradas (`workspace-write` vira
  `default`/`acceptEdits` conforme `Policy`); `bypass` só é aceito se o usuário
  configurou permissões para isso? **Não**: o app móvel só pode pedir `default`,
  `acceptEdits` ou `plan`; `bypass` → `400 bad_request`.
- `model` ausente usa `defaultModel`. Model desconhecido → o runtime decide;
  erros viram evento `failed`, não HTTP 400.
- Se a sessão se chama "Nova conversa"/"untitled" e ainda não tem mensagem do
  usuário, renomeie para o começo do texto (primeira linha, até 60 chars).
- Resposta imediata `202 {turnId, sessionId, userMessageId:null|number}`.
  `turnId` é um id aleatório hex de 24–32 chars. O turno roda em thread própria.
- O evento `done`/`failed`/`cancelled` é sempre publicado no stream.
- Eventos que chegam antes de o app abrir o SSE ficam no buffer do gateway
  (e no buffer local); por isso o app pode abrir o stream com `after=0` depois
  do `202`.

### `GET /v1/turns/:turnId`
`200 {turnId, sessionId, state:"running"|"done"|"cancelled"|"failed",
startedAt, endedAt:number|null, report:TurnReport|null, error:string|null}`.
`TurnReport` tem os campos do evento `done` (abaixo). Turno desconhecido → `404`.
Use isto para recuperar o estado após queda do gateway/no reconnect.

### `POST /v1/turns/:turnId/cancel`
`200 {ok:boolean, state}`. Chama o `Cancel` do runtime; o turno publica
`cancelled` (ou `done` se já terminou). Idempotente.

### `POST /v1/turns/:turnId/approvals`
Body `{approvalId:123, decision:"allow"|"allow_session"|"allow_project"|"deny"}`.
`200 {ok:boolean}`; `ok:false` se o turno não está mais esperando. O runtime
recebe `Approval::AllowOnce|AllowSession|AllowProject|Deny`.

### `POST /v1/turns/:turnId/questions`
Body `{questionId:123, answers:["texto", "..."]}` → `200 {ok:boolean}`;
`QuestionSender::answer(id, answers)`. `ok:false` se expirou.

### `POST /v1/turns/:turnId/steer`
Body `{text:"..."}` → `202 {ok:boolean}` (envia pelo `InboxSender`; se o runtime
não aceitar mais, `ok:false`). Opcional para o app, mas o backend deve expor.

### `POST /v1/pairing` (somente API local)
Sem body. Requer conector de gateway ativo; senão `503 {error, code:
"gateway_unavailable"}`. Chama o gateway e devolve `200 {code, expiresAt,
expiresIn, gatewayUrl, deepLink}`. O app nunca chama esta rota pelo gateway.

## Eventos (SSE)

Formato de cada evento:
```text
id: <seq inteiro começa em 1>
event: <type>
data: <json de data>

```
O gateway adiciona heartbeat `: ping\n\n` a cada 15 s. O cliente reconecta com
`?after=<último id>` ou `Last-Event-ID`. O gateway responde
`Content-Type: text/event-stream; charset=utf-8`, `Cache-Control: no-cache`,
`Connection: keep-alive`, `X-Accel-Buffering: no`.
Se `after` for maior que o último seq, espera novos. Se o stream não existe
(expirou ou gateway reiniciou) → `404 {error, code:"stream_not_found"}`; o app
então chama `GET /v1/turns/:id` e recarrega a sessão se o turno terminou.
`after` ausente = 0 (replay completo do buffer).

O PC envia a mesma sequência para o gateway (`POST /agent/events`) e para o
SSE local (quando aberto); o `seq` local e o do gateway são independentes.

| `type` | `data` |
| --- | --- |
| `delta` | `{text}` — pedaço da resposta do modelo (renderizar imediatamente) |
| `reasoning` | `{text}` — raciocínio incremental (bloco recolhível) |
| `step` | `{n}` — início de uma chamada ao modelo (1-based) |
| `tool_call` | `{id,name,args}` — `args` é string JSON crua |
| `tool_result` | `{id,name,ok,preview}` — `preview` limitado (~4000 chars) |
| `tool_progress` | `{toolCallId,tool,chunk}` — saída incremental; o app pode acumular no card |
| `approval` | `{id,tool,summary,always}` — `always` é string ou null; bloqueia o turno até a resposta |
| `question` | `{id,questions:[{question,header,options:[{label,description}],multiSelect}]}` — bloqueia até resposta |
| `notice` | `{text}` — aviso para a pessoa |
| `usage` | `{input,output,cacheRead,cacheWrite,ttftMs,window}` |
| `compacted` | `{before,after}` — compactação de contexto |
| `tasks` | `{items:[{id,sessionId,subject,description,status,blocks,blockedBy,createdAt,updatedAt}]}` — lista inteira; substitui |
| `subagent` | `{id,name,state,summary,model}` — state: running/done/limited/failed/cancelled |
| `subagent_change` | `{id,change}` — repassado do runtime |
| `route` | `{accountId,provider,model,attempts}` |
| `token_saved` | `{tool,beforeBytes,afterBytes}` |
| `steered` | `{text}` |
| `skills_loaded` | `{names:[...]}` |
| `done` | `{turnId,sessionId,messageId,userMessageId,text,promptTokens,completionTokens,cacheReadTokens,cacheWriteTokens,savedTokens,modelUsed,accountId,stopReason}` |
| `failed` | `{turnId,sessionId,message}` — erro legível (use `explain::headline` para ProviderError) |
| `cancelled` | `{turnId,sessionId}` |

Regras:
- `delta`/`reasoning` são incrementais; o app acumula por turno.
- Exatamente um evento terminal (`done`, `failed` ou `cancelled`) por turno.
- `done.text` é o texto final completo; se o app perdeu deltas, pode substituir
  pelo texto final. `messageId` é o id da mensagem assistant persistida.
- `approval`/`question` podem ocorrer várias vezes no mesmo turno, em sequência.
  Após responder, o app marca o card como resolvido e aguarda o próximo evento.
- O backend usa `RunEvent` do runtime; `RunEvent::Done` é interno e não vira
  evento SSE — o backend publica `done`/`failed`/`cancelled` ao final.
- `messageId`/`userMessageId` podem ser `null` se o runtime não os retornou.

## Configuração do gateway

`gateway/zerith-gateway.mjs --config /caminho/config.json`. Campos:
```json
{
  "bind": "0.0.0.0",
  "port": 8443,
  "publicUrl": "https://seu-host:8443",
  "agentId": "pc-principal",
  "agentToken": "<32+ bytes aleatórios; somente no servidor>",
  "stateFile": "/var/lib/zerith-gateway/state.json",
  "tlsCert": "/caminho/fullchain.pem",
  "tlsKey": "/caminho/privkey.pem",
  "pairTtlSeconds": 300,
  "maxBodyBytes": 2097152
}
```
`tlsCert`/`tlsKey` ausentes = HTTP (somente para desenvolvimento/testes).
`agentToken` também pode vir de `ZERITH_GATEWAY_AGENT_TOKEN`. Nunca grave o
token em log. Estado persistido: `{version:1, devices:[{id,name,platform,
createdAt,lastSeenAt,tokenHash}]}` com escrita atômica e permissão 0600.

## CLI do PC

```text
zerith mobile serve [--bind 127.0.0.1:8787] [--workspace PATH]
                    [--gateway URL] [--token TOKEN] [--name "PC-Marina"]
zerith mobile pair  [--server http://127.0.0.1:8787]
zerith mobile status [--server http://127.0.0.1:8787]
```

`serve` também lê `<raiz do Zerith>/mobile.toml`:
```toml
gateway = "https://…"
token = "…"
name = "PC-Marina"
bind = "127.0.0.1:8787"
workspace = "C:\\NOC\\runbooks"
```
Flags > variáveis `ZERITH_MOBILE_GATEWAY`/`ZERITH_MOBILE_TOKEN`/`ZERITH_MOBILE_NAME`
> arquivo. `pair` chama `POST /v1/pairing` e imprime código, URL, deep link e
QR; `status` imprime saúde local, gateway configurado e se o conector está
conectado. O processo `serve` precisa continuar rodando; mensagens claras de
log (sem tokens) para: API ouvindo, conector online/offline/reconectando,
turnos iniciados/terminados.

## Datas e tamanhos

- Timestamps em milissegundos desde a época (i64).
- `preview` de sessão: até 160 chars, primeira linha não vazia, `…` se cortado.
- `tool_result.preview` e `question` são os do runtime; o backend pode limitar
  preview a 8000 chars para caber no relay.
- Limite de corpo JSON no gateway: 2 MiB; no PC: 4 MiB.
