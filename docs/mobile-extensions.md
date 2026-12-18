# Zerith Mobile v1.2 — Inventário, Memória, Uso e Segurança

Adendo ao [contrato principal](mobile-protocol.md). Rotas novas, todas
**somente leitura** no PC (nenhuma altera inventário, memória ou
configurações). O gateway encaminha as rotas do PC; as de dispositivos são
atendidas pelo próprio gateway. Autenticação, erros e CORS seguem o contrato
principal — lembrando que **só o gateway** responde CORS: a API local do PC
não emite `Access-Control-*` e recusa `Origin` de navegador (`403 forbidden`).
Respostas em camelCase, tempos em ms.

## Gateway — dispositivos pareados

- `GET /v1/devices` (Bearer do dispositivo) →
  `200 {devices:[{id,name,platform,createdAt,lastSeenAt,current:boolean}],
  currentDeviceId}`. Ordenado: dispositivo atual primeiro, depois `lastSeenAt`
  desc. Nunca inclui hash/token. Atualiza `lastSeenAt` do dispositivo atual.
- `DELETE /v1/devices/:id` (Bearer do dispositivo) →
  `200 {ok:true, revokedCurrent:boolean}`. Remove o dispositivo do estado
  persistido; se for o atual, o Bearer deixa de valer nas próximas chamadas.
  Desconhecido → `404 {error,code:"not_found"}`. Um dispositivo nunca revoga em
  nome de outro.
- `POST /v1/devices/revoke-others` (Bearer do dispositivo) →
  `200 {ok:true, revoked:number}`. Remove todos os dispositivos exceto o atual.
- Limite: 32 dispositivos pareados; pareamento além disso → `409
  {error,code:"too_many_devices"}` (revogue algum antes).
- Cabeçalhos de segurança em todas as respostas do gateway:
  `X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`,
  `Referrer-Policy: no-referrer`, `Permissions-Policy:
  camera=(),microphone=(),geolocation=()`,
  `Strict-Transport-Security: max-age=31536000` (quando `publicUrl` é https).
  CORS continua `Access-Control-Allow-Origin: *` (a autenticação é Bearer, sem
  cookies/credenciais ambientais; outro site não consegue ler o token).
- Logs: `device_revoked` (ids), `device_revoked_others` (count), sem tokens.

## PC — `GET /v1/inventory`

Lê o inventário real (`inventory.toml` global + pasta atual, estados passivos em
`inventory_state.json`). **Nunca retorna** `secret_ref`, `default_secret_ref`,
`enable_secret_ref`, `snmp_community_ref`, `identity_file`, `fallback_access`
cru, senhas, tokens ou valores do cofre. `description` e `lastDetail` passam por
`zerith_security::redact` + redação adicional de padrões de credencial
(`senha|password|passwd|secret|token|api_key|community` seguidos de `:`/`=`/
`no cofre`) antes de sair; `description` limitada a 600 chars e `lastDetail` a
200.

```json
{
  "generatedAt": 1797544000000,
  "summary": {"total": 42, "clients": 7, "online": 18, "offline": 5, "unknown": 19},
  "clients": [{
    "client": "alfa",
    "total": 3, "online": 1, "offline": 1, "unknown": 1,
    "devices": [{
      "id": "alfa/borda",
      "name": "borda", "client": "alfa", "site": null,
      "host": "198.51.100.10", "port": 9090, "user": "netops",
      "vendor": "mikrotik_router_os", "role": "border", "transport": "ssh",
      "jumpHost": null,
      "tags": ["alfa", "producao"],
      "description": "texto redigido ou null",
      "observedHostname": null, "detectedOs": null,
      "lastReachable": true, "lastSeenAt": 1797219594000,
      "lastRttMs": null, "lastDetail": "net_connect (conectado)",
      "credentialConfigured": true
    }]
  }]
}
```

- `id` estável: `<client ou "_">/<name>`.
- `lastReachable`: `true` (online), `false` (offline) ou `null` (sem estado).
  `lastSeenAt` em ms (o `inventory_state.json` guarda segundos; converter).
- `vendor`, `role`, `transport` são os nomes do runtime (ex.:
  `mikrotik_router_os`, `border`, `ssh`); o app pode traduzir/exibir chips.
- Grupos ordenados por `client` (A→Z, `null` por último); dentro do grupo,
  online primeiro, depois nome. Clientes sem dispositivos são omitidos.
- `credentialConfigured`: booleano (existe credencial no cofre para o
  dispositivo ou herdada do cliente), sem revelar o nome da entrada.
- Hosts/portas/usuários são dados de inventário reais; o app só os mostra para
  dispositivo pareado. Não há endpoint de probe/ssh/backup no app nesta versão.
- Erros de leitura → `500 {error,code:"internal_error"}` sem vazar caminhos.

## PC — `GET /v1/memory?limit=200`

`limit` opcional, inteiro 1..=500 (default 200). Lê o mesmo banco do desktop,
escopo `all` (`Scope::all()`), o mesmo usado pela tela Memória do desktop.
Texto de fatos e páginas passa por `zerith_security::redact`.

```json
{
  "scope": "all",
  "paused": false,
  "facts": [{
    "id": 12, "kind": "fact", "text": "texto redigido",
    "confidence": "confirmed", "proofCount": 3,
    "source": "manual", "occurredAt": null,
    "createdAt": 1797544000000, "updatedAt": 1797544000000,
    "superseded": false
  }],
  "pages": [{
    "id": 1, "slug": "perfil", "title": "Perfil",
    "content": "markdown redigido", "updatedAt": 1797544000000,
    "dirty": false
  }],
  "counts": {"facts": 1, "pages": 1}
}
```

- `kind`: `preference|fact|decision|project|instruction|entity`.
- `confidence`: `confirmed|inferred`; `superseded`: `superseded_by.is_some()`.
- Ordenação: fatos por `updatedAt` desc, `id` desc; páginas por `updatedAt`
  desc. Apenas leitura; não cria/edita/apaga fatos nem páginas.
- Sem banco/erro de leitura → `500 internal_error` legível, sem caminhos.

## PC — `GET /v1/usage?hours=24`

`hours` opcional, inteiro 1..=720 (default 24). Agrega `usage_records` do mesmo
`zerith.db` via `Store::usage_summary(hours)`. Nunca retorna prompts, respostas,
chaves ou `lastError`.

```json
{
  "hours": 24,
  "generatedAt": 1797544000000,
  "totals": {
    "promptTokens": 120000, "completionTokens": 8000, "totalTokens": 128000,
    "cacheReadTokens": 40000, "cacheWriteTokens": 2000,
    "savedTokens": 5000, "requests": 37
  },
  "activeAccount": "opencode-go", "activeModel": "deepseek-v4.1-flash",
  "accounts": [{
    "accountId": "opencode-go", "provider": "opencode-go",
    "promptTokens": 1, "completionTokens": 2, "totalTokens": 3,
    "cacheReadTokens": 0, "cacheWriteTokens": 0,
    "savedTokens": 0, "requests": 1,
    "lastModel": "deepseek-v4.1-flash", "lastUsedAt": 1797544000000
  }],
  "models": [{
    "model": "deepseek-v4.1-flash", "provider": "opencode-go", "roleKind": "main",
    "promptTokens": 1, "completionTokens": 2, "totalTokens": 3,
    "cacheReadTokens": 0, "cacheWriteTokens": 0,
    "savedTokens": 0, "requests": 1
  }]
}
```

- `totalTokens = promptTokens + completionTokens`.
- `accounts` ordenado por `totalTokens` desc; `models` por `totalTokens` desc.
- `rateLimits` e `cooldownUntil` (ms, 0 = sem cooldown) podem ser incluídos em
  `accounts`; `lastError` não é exposto.
- Janela sem uso → arrays vazios e totais zero, HTTP 200.

## App — navegação, bloqueio e dispositivos

- Abas inferiores (hairline, fundo `--bg-chrome`/`--bg-base`, acento
  monocromático): **Conversas**, **Inventário**, **Memória**, **Uso**,
  **Ajustes** — visíveis só nas telas raiz; chat e onboarding ocupam a tela.
  Rotas hash: `#/home`, `#/inventory`, `#/memory`, `#/usage`, `#/settings`
  (compatíveis com o roteador atual; o chat continua como rota própria).
- **Inventário**: busca (nome, host, cliente, tags, vendor, descrição), chips de
  status (Todos/Online/Offline/Sem status), agrupamento por cliente, resumo,
  detalhe em sheet com campos e descrição redigida; copiar host; estados
  vazio/erro/offline. Sem ações de rede.
- **Memória**: abas Fatos / Páginas; busca local; filtro por tipo; texto longo
  recolhível; estados vazios; aviso quando pausada; somente leitura.
- **Uso**: seletor de janela 24 h / 7 dias / 30 dias; cartões de totais
  (requisições, tokens, cache, economia); listas por modelo e por conta; estado
  vazio.
- **Ajustes → Segurança**: bloqueio do app (Face ID/Touch ID/senha do aparelho)
  quando nativo; trocar gateway/despair; dispositivos pareados (via
  `/v1/devices`), revogar outro dispositivo e "remover outros dispositivos".
  Em modo demo, dados simulados; no navegador sem bridge biométrico o toggle
  fica desabilitado com explicação.
- **Bridge nativo adicional**: `authenticate({reason})` → `{ok:boolean,
  biometryType?: "faceId"|"touchId"|"passcode"|"none", error?:{code,message}}`;
  `getDeviceInfo` informa `biometryAvailable`/`biometryType`. Ao voltar do
  segundo plano, o app nativo cobre o conteúdo (privacidade no app switcher)
  e, se o bloqueio estiver ligado, exige autenticação de novo.
