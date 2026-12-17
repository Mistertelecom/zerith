# Zerith iOS — contrato do bridge nativo (JS ⇄ Swift)

Este documento é o contrato congelado entre o app web (`apps/ios/web/src/lib/bridge.ts`,
`deepLink.ts`, `storage.ts`) e o shell nativo Swift (`apps/ios/Zerith/AppModel.swift`,
`KeychainStore.swift`, `QRScannerView.swift`). O shell **não** interpreta regras de
negócio: ele só expõe capacidades do iOS e entrega eventos. O app web continua
funcionando fora do app nativo (navegador/PWA) com fallbacks próprios.

Implementação de referência no shell: `AppModel.swift`
(`bootstrapScript`, `handleBridgeMessage`, `resolve*`, `deliverPendingDeepLinks`).

## 1. Detecção (injetado pelo Swift em `documentStart`)

Antes de qualquer script da página, apenas no main frame, o shell injeta:

```js
window.__ZERITH_NATIVE__ = true;              // BOOLEAN — nunca tem métodos
window.__zerithNativePlatform = "ios";
window.__ZERITH_NATIVE_VERSION__ = "1.0.0";   // versão do contrato/shell
window.__ZERITH_APP_VERSION__ = "1.0.0";      // CFBundleShortVersionString
window.__ZERITH_BUILD__ = "1";                // CFBundleVersion
window.__ZERITH_DEMO__ = true | false;        // true somente em modo demo
```

- `window.__ZERITH_NATIVE__ === true` é o teste de "estou no app nativo" (usado
  para preferir Keychain em vez de `localStorage`).
- O transporte é **somente** `window.webkit.messageHandlers.zerith.postMessage`.
  Não existe `window.__zerithBridge`, nem `__ZERITH_NATIVE__.postMessage`/`.invoke`.
  Se o objeto `webkit.messageHandlers.zerith` não existir, o JS deve usar o
  fallback (localStorage/browser).
- `window.__ZERITH_DEMO__` é `true` quando o app é lançado com `--demo`/`-demo`
  (ou env `ZERITH_DEMO=1`); nesse caso o shell também carrega
`zerithapp://localhost/index.html?demo=1` (query string visível em `location.search`). Sem demo,
  não há query e o global é `false`. O app web deve ler qualquer um dos dois
  sinais (`?demo=1` **ou** `__ZERITH_DEMO__ === true`).

## 2. Chamada JS → Swift

```js
window.webkit.messageHandlers.zerith.postMessage({
  id: "req-1",              // string única gerada pelo JS (obrigatória)
  action: "getSecret",      // string (obrigatória)
  key: "zerith.deviceToken" // demais parâmetros no nível de topo
});
```

- `id` é devolvido exatamente como veio (string; se o JS mandar número, o Swift
  converte para string). Sem `id`, a mensagem é ignorada (não há como responder).
- Parâmetros no topo do objeto. O Swift também aceita `{ id, action, params: {...} }`
  (se `params` existir, ele é usado como fonte dos parâmetros).
- Corpo como string JSON também é tolerado (`message.body` string → parse).
- Nunca envie segredos em `action`/`id`; o shell não loga o corpo das mensagens.
- O shell **não** impõe timeout: cada chamada é respondida quando termina
  (`scanQR` e `share` podem ficar abertos por tempo indefinido). O JS aplica o
  próprio timeout (request timeout) — recomendado: 15 s para ações normais,
  120 s para `scanQR`, e tratar `timeout`/`cancelled` de forma silenciosa.
- Ação desconhecida **não derruba o app**: responde
  `{ok:false, error:{code:"unknown_action", message:"..."}}`.

## 3. Resposta Swift → JS

O shell chama sempre a mesma função global, com **dois argumentos**:

```js
window.__zerithBridgeResolve(idString, resultJsonString)
```

- `idString`: o `id` da requisição.
- `resultJsonString`: uma **string JSON**. O JS deve fazer
  `typeof result === "string" ? JSON.parse(result) : result` (o shell manda
  string; aceita-se objeto por tolerância).
- O JS deve instalar `window.__zerithBridgeResolve` no boot
  (`installBridgeResolver` em `bridge.ts`) antes de disparar chamadas.
- O shell responde uma única vez por requisição, na main thread.

### Envelope de sucesso

```json
{ "ok": true, "value": <valor>, "data": <mesmo valor> }
```

`value` e `data` são idênticos (o JS lê `value`, com fallback para `data`).

### Envelope de erro

```json
{
  "ok": false,
  "error": { "code": "invalid_params", "message": "texto legível em pt-BR" },
  "code": "invalid_params",
  "message": "texto legível em pt-BR"
}
```

Cancelamento do scanner inclui também `"cancelled": true` no topo:

```json
{ "ok": false, "cancelled": true, "error": { "code": "cancelled", "message": "Leitura cancelada." }, "code": "cancelled", "message": "Leitura cancelada." }
```

Códigos de erro usados pelo shell: `invalid_params`, `keychain_error`,
`unknown_action`, `busy`, `invalid_url`, `open_failed`, `share_failed`,
`badge_failed`, `cancelled`, `permission_denied`, `unavailable`, `scan_failed`.

## 4. Ações

Tabela completa. `→` indica o `value` devolvido no envelope de sucesso.

| `action` | Parâmetros | Resposta | Observações |
| --- | --- | --- | --- |
| `getSecret` | `key: string` (não vazia) | `string` ou `null` | `null` = item não existe (não é erro). Erro de Keychain → `keychain_error`. |
| `setSecret` | `key: string`, `value: string` | `true` | Cria/atualiza no Keychain. `value` precisa ser string (não aceita número/objeto). |
| `deleteSecret` | `key: string` | `true` | Idempotente: apagar item inexistente é sucesso. |
| `haptic` | `style` **ou** `kind`: `light`\|`medium`\|`heavy`\|`soft`\|`rigid`\|`success`\|`warning`\|`error`\|`selection` | `true` | Default/valor desconhecido → `light`. Impacto (`UIImpactFeedbackGenerator`), notificação (`UINotificationFeedbackGenerator`) ou seleção (`UISelectionFeedbackGenerator`). No simulador é no-op. Fire-and-forget no JS é ok. |
| `scanQR` | — | `string` com o texto do QR | Abre um `fullScreenCover` nativo com câmera AVFoundation. Só resolve quando o usuário lê um QR ou fecha. Erros: `cancelled` (fechou), `permission_denied` (câmera negada/restrita), `unavailable` (simulador/sem câmera), `scan_failed`, `busy` (já há leitura aberta). |
| `share` | `title?`, `text?`, `url?` (ao menos um) | `true` | Apresenta `UIActivityViewController` (share sheet). Resolve **ao apresentar**, não espera o usuário concluir/cancelar. `url` só é aceita com scheme `http`, `https`, `mailto` ou `tel`. No iPad o popover é ancorado no centro da tela. Erros: `invalid_params`, `share_failed`. |
| `openUrl` | `url: string` | `true` | Abre no app padrão via `UIApplication.shared.open`. Schemes permitidos: `http`, `https`, `mailto`, `tel`, `sms`. Outros → `invalid_url`. Se o iOS recusar → `open_failed`. |
| `getDeviceInfo` | — | objeto (ver abaixo) | Modelo, nome, versão de iOS, versão/build do app, bundle id, locale. |
| `setBadge` | `count: number` | `true` | Best-effort via `UNUserNotificationCenter.setBadgeCount` (iOS 16+). Pede autorização de badge na primeira vez. Pode falhar com `badge_failed`. Não é usado no fluxo normal do app web. |
| `clearBadge` | — | `true` | Zera o badge (best-effort, mesma via). |
| `appReady` | — | `{ demo: boolean, native: true, launchUrl: string\|null }` | Handshake opcional/recomendado. O JS avisa que `window.__zerithDeepLink` já está registrado; o shell entrega deep link pendente imediatamente antes de resolver. `launchUrl` é a URL pendente/última entregue (ou `null`). |

### `getDeviceInfo` — forma do objeto

```json
{
  "native": true,
  "platform": "ios",
  "model": "iPhone",
  "machine": "iPhone16,1",
  "name": "iPhone de João",
  "systemName": "iOS",
  "systemVersion": "18.5",
  "appVersion": "1.0.0",
  "build": "1",
  "bundleId": "com.zerith.mobile",
  "locale": "pt_BR"
}
```

Todos os campos são strings, exceto `native` (boolean). `name` é o nome do
aparelho (o iOS pode devolver apenas "iPhone" sem entitlement de nome);
`machine` é o identificador de hardware (`uname`).

### Chaves de Keychain usadas pelo app web

O shell aceita qualquer `key` não vazia (até onde o Keychain permitir). O app
web usa (`apps/ios/web/src/lib/storage.ts`):

- `zerith.deviceToken` — bearer do dispositivo (segredo principal)
- `zerith.gatewayUrl` — URL base do gateway
- `zerith.device` — JSON dos metadados do dispositivo
- `zerith.pendingPair` — opcional/reservado

Implementação (`KeychainStore.swift`):

- `kSecClassGenericPassword`
- `kSecAttrService` = **`com.zerith.mobile`** (fixo)
- `kSecAttrAccount` = `key`
- `kSecAttrAccessible` = **`kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`**
  (disponível após o primeiro desbloqueio; não sai do dispositivo, não entra em
  backup/iCloud)
- `kSecValueData` = UTF-8 da string
- `setSecret` = `SecItemUpdate`; se `errSecItemNotFound`, `SecItemAdd`.
  `deleteSecret` = `SecItemDelete` (idempotente). `getSecret` = `SecItemCopyMatching`.

O shell não injeta nem lê o token: o app web chama `getSecret` no boot e decide
onboarding × home. O shell nunca loga valores de segredo.

> Observação de segurança: `storage.ts` mantém um espelho em `localStorage` como
> fallback (inclusive no modo nativo, para resiliência a falha do Keychain). No
> caminho feliz o token é gravado e lido no Keychain; o espelho é uma decisão do
> app web, fora do shell. Para endurecer, basta o web não espelhar segredos
> quando `window.__ZERITH_NATIVE__ === true`.

## 5. Eventos Swift → JS

O JS deve definir estas funções em `window` no boot (antes do primeiro render).
O shell só chama se existirem (`typeof ... === "function"`), dentro de `try/catch`.

### `window.__zerithDeepLink(url)`

Recebe a URL crua do deep link `zerith://pair?...` — o shell **não** faz parsing:

- `zerith://pair?d=<base64url sem padding de {"v":1,"url":gatewayUrl,"code":code}>`
- `zerith://pair?url=<gateway>&code=<XXXX-XXXX>`

Origem:

1. `.onOpenURL` (app já aberto): entrega imediata se o WebView já carregou.
2. App fechado / WebView ainda carregando: a URL fica pendente e é entregue no
   `didFinish` do WKWebView; se `window.__zerithDeepLink` ainda não existir, o
   shell tenta de novo a cada 250 ms por até 40 vezes (~10 s).
3. `appReady` vindo do JS: dispara a entrega imediata do pendente.

Antes de chamar `__zerithDeepLink`, o shell define
`window.__ZERITH_INITIAL_DEEPLINK__ = url` (o app web também aceita esse global
como fonte). Se a página não tiver handler de deep link (build sem suporte), a
entrega é descartada após as tentativas — sem travar nada.
Links `zerith://` clicados dentro da página também são encaminhados a este
mesmo caminho (`decidePolicyFor`).

### `window.__zerithNativeLifecycle(state)`

`state` ∈ `"active"` | `"inactive"` | `"background"`.

- `didBecomeActive` → `"active"`; `willResignActive` → `"inactive"`;
  `didEnterBackground` → `"background"`.
- Também envia `"active"` no `didFinish` do carregamento inicial.
- O app web pode pausar polling/SSE em `background` e retomar em `active`.
- Só é chamado depois que o WebView terminou de carregar (`isWebReady`).

## 6. Modo demo (`--demo` / `ZERITH_DEMO=1`)

- Launch arg `--demo` (ou `-demo`, `--zerith-demo`) **ou** variável de ambiente
`ZERITH_DEMO=1|true|yes` → o shell carrega `zerithapp://localhost/index.html?demo=1` e injeta
  `window.__ZERITH_DEMO__ = true`.
- Sem isso → `zerithapp://localhost/index.html` sem query e `window.__ZERITH_DEMO__ = false`.
- O modo demo é decidido uma vez no início do processo (`AppModel.init`).
- O app web usa `?demo=1`/`__ZERITH_DEMO__` para abrir a home com dados
  simulados (streaming fake, sem backend). `?demo=0` na URL força modo real
  (lógica do app web; o shell não anexa `demo=0`).
- Para screenshots: `xcrun simctl launch <udid> com.zerith.mobile --demo`;
  `ZERITH_DEMO=1` também funciona com `SIMCTL_CHILD_ZERITH_DEMO=1 xcrun simctl launch ...`.
- Para forçar o onboarding em modo demo, o app web aceita `?onboarding=1` — o
  shell não anexa esse parâmetro; use o launch normal sem token.
- **`--fresh`** (ou `-fresh`): o shell anexa `?fresh=1` à URL (sem mudar o modo
  demo). O app web então **limpa as credenciais salvas** (`clearCredentials` →
  `deleteSecret` no Keychain + remoção do espelho em localStorage) e abre o
  onboarding. É o que o script de screenshots usa em `01-onboarding.png` para
  ser determinístico mesmo se o Keychain do simulador ainda tiver um token
  antigo. O launch normal (sem argumentos) continua lendo o Keychain
  normalmente; não use `--fresh` num aparelho pareado se não quiser deslogar.
- Combinações: `--demo --fresh` → `?demo=1&fresh=1` (o app web decide; no modo
  demo do web o `fresh` não força onboarding — para isso use `?onboarding=1`
  via URL, que o shell não anexa).

## 7. Navegação, links e conteúdo

- O app é um bundle local servido por `WKURLSchemeHandler` em
  **`zerithapp://localhost/index.html`** (pasta `Zerith.app/Web/`). O shell
  **não** desliga a segurança do WebKit e não usa `file://`: ES modules do
  Vite não executam em `loadFileURL`, então o bundle tem origem própria (ver
  README §1 e `BundleSchemeHandler.swift`). Nada de
  `allowUniversalAccessFromFileURLs`/`allowFileAccessFromFileURLs`.
  `location.protocol` é `"zerithapp:"` (não é `http:`/`https:`/`file:`) — o
  app web já trata isso (ex.: service worker só registra em http/https).
- Requisições `fetch`/XHR/SSE para o gateway HTTPS funcionam normalmente sujeitas
  a CORS (origem `zerithapp://localhost`); o gateway responde
  `Access-Control-Allow-Origin: *` e aceita `Authorization` (ver
  `docs/mobile-protocol.md` e `gateway/`). O shell não intercepta essas chamadas
  e não faz proxy delas.
- Navegações http(s) a partir do conteúdo (links `<a href>`, `location.href`,
  `window.open`, `target="_blank"`, redirects) **não** carregam dentro do
  WebView: abrem no Safari/app padrão via `UIApplication.shared.open`, e a
  navegação é cancelada. `mailto:`, `tel:`, `sms:` idem.
- `zerith://...` clicado na página → `window.__zerithDeepLink(url)`.
- `zerithapp://localhost/...` (o bundle), `about:`, `data:` e `blob:` são
  permitidos. `file:` não é usado nem necessário.
- `WKUIDelegate` implementa `alert()`, `confirm()` e `prompt()` de JS com
  `UIAlertController` nativo (OK/Cancelar em pt-BR), para robustez; o app web
  usa componentes próprios, não esses diálogos.
- O shell não injeta CSS/JS de UI no bundle (só os globais do item 1). O visual
  é 100% do app web.

## 8. Compatibilidade e versionamento

- `window.__ZERITH_NATIVE_VERSION__` = `"1.0.0"` (versão deste contrato).
- Mudanças incompatíveis exigem nova versão do contrato + atualização dos dois
  lados (`apps/ios/Zerith` e `apps/ios/web/src/lib/bridge.ts`).
- O app web pode detectar ações ausentes: erro `unknown_action` é estruturado e
  não derruba o shell.
- Os nomes de ações em `NativeAction` (`bridge.ts`) e `handleBridgeMessage`
  (`AppModel.swift`) devem permanecer idênticos. `scripts/validate.py` verifica
  a presença de todas as ações no Swift e os marcadores do contrato nos dois
  documentos.

## 9. Roteiro de teste manual (simulador/aparelho)

1. Boot nativo sem segredos → onboarding (o app web chama `appReady` e
   `getSecret`; o shell responde `null`).
2. Botão de háptico → `haptic` responde `{ok:true}` (sem efeito no simulador).
3. Câmera/QR no simulador → `scanQR` responde `unavailable` após "Fechar"; em
   aparelho físico, negar a permissão → `permission_denied`; permitir e apontar
   para o QR do `zerith mobile pair` → retorna `zerith://pair?d=...`.
4. Compartilhar → share sheet nativo abre; no iPad, popover central.
5. Link externo no app web → abre no Safari; o WebView permanece no app.
6. `xcrun simctl openurl booted "zerith://pair?d=..."` com o app aberto →
   `__zerithDeepLink` recebe a URL e o app web abre o pareamento; repetir com o
   app fechado (cold start) → URL pendente entregue após o carregamento.
7. Parear num gateway real → `setSecret` grava `zerith.deviceToken` etc.;
   matar e reabrir o app → `getSecret` devolve o token e a home abre; logout →
   `deleteSecret` e onboarding volta.
8. `xcrun simctl launch booted com.zerith.mobile --demo` → home demo.
