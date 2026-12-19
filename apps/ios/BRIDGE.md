# Zerith iOS — contrato do bridge nativo (JS ⇄ Swift)

Este documento é o contrato congelado entre o app web (`apps/ios/web/src/lib/bridge.ts`,
`deepLink.ts`, `storage.ts`) e o shell nativo Swift (`apps/ios/Zerith/AppModel.swift`,
`KeychainStore.swift`, `QRScannerView.swift`, `PrivacyShield.swift`). O shell
**não** interpreta regras de negócio: ele só expõe capacidades do iOS e entrega
eventos. O app web continua funcionando fora do app nativo (navegador/PWA) com
fallbacks próprios.

**Versão atual: 1.2.0** (Modo de Voz nativo — aditivo e compatível com 1.0/1.1):
adiciona ações `setVoiceOrbVisible`, `voiceStart`, `voiceStop`, `voiceSpeak`,
`voiceCancelSpeech`, `voiceSetState`, `voiceSetApproval` e evento
`window.__zerithVoiceEvent(jsonString)` (ver seção 4).

Versão anterior 1.1.0 (v1.2 do produto): ação `authenticate` (LocalAuthentication /
Face ID / Touch ID / senha do aparelho), campos `biometryAvailable`,
`biometryType` e `passcodeAvailable` em `getDeviceInfo`, escudo de privacidade
nativo (app switcher / captura de tela) e Keychain com
`kSecAttrAccessibleWhenUnlockedThisDeviceOnly`.

Implementação de referência no shell: `AppModel.swift`
(`bootstrapScript`, `handleBridgeMessage`, `resolve*`, `deliverPendingDeepLinks`).

## 1. Detecção (injetado pelo Swift em `documentStart`)

Antes de qualquer script da página, apenas no main frame, o shell injeta:

```js
window.__ZERITH_NATIVE__ = true;              // BOOLEAN — nunca tem métodos
window.__zerithNativePlatform = "ios";
window.__ZERITH_NATIVE_VERSION__ = "1.1.0";   // versão do contrato/shell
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
Na ação `authenticate` os códigos são o conjunto específico
`cancelled` | `unavailable` | `denied` | `failed` (ver abaixo).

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
| `getDeviceInfo` | — | objeto (ver abaixo) | Modelo, nome, versão de iOS, versão/build do app, bundle id, locale e suporte a autenticação do aparelho (`biometryAvailable`, `biometryType`, `passcodeAvailable`). |
| `setBadge` | `count: number` | `true` | Best-effort via `UNUserNotificationCenter.setBadgeCount` (iOS 16+). Pede autorização de badge na primeira vez. Pode falhar com `badge_failed`. Não é usado no fluxo normal do app web. |
| `clearBadge` | — | `true` | Zera o badge (best-effort, mesma via). |
| `authenticate` | `reason?: string` | `{ ok: true, biometryType: "faceId"\|"touchId"\|"passcode" }` (ver abaixo) | Autentica com Face ID/Touch ID e fallback para a senha do aparelho (`LAContext.evaluatePolicy(.deviceOwnerAuthentication)`). Exceção restrita: com biometria inscrita e sem senha configurada (típico do simulador), usa `.deviceOwnerAuthenticationWithBiometrics`. Roda na main thread; só um prompt por vez. Erros: `cancelled`, `unavailable`, `denied`, `failed`. |
| `appReady` | — | `{ demo: boolean, native: true, launchUrl: string\|null }` | Handshake opcional/recomendado. O JS avisa que `window.__zerithDeepLink` já está registrado; o shell entrega deep link pendente imediatamente antes de resolver. `launchUrl` é a URL pendente/última entregue (ou `null`). |
| `setVoiceOrbVisible` | `visible: boolean` | `true` | Mostra/oculta o orb flutuante nativo do Modo de Voz (ao ocultar, encerra captura e fala). |
| `voiceStart` | — | `true` | Expande o overlay e inicia captura `AVAudioEngine` + `SFSpeechRecognizer` (`pt-BR`, on-device quando disponível). |
| `voiceStop` | — | `true` | Para a captura de áudio atual. |
| `voiceSpeak` | `text: string` | `true` | Enfileira frase no `AVSpeechSynthesizer` (fala imediata e sequencial, respeitando mudo). |
| `voicePlayAudio` | `audioBase64: string`, `caption?: string` | `true` | Reproduz áudio natural MP3 retornado pela OpenRouter via `AVAudioPlayer` em fila contínua (com fallback automático para `voiceSpeak`). |
| `voiceSetConfig` | `useCloudStt: boolean` | `true` | Ativa/desativa gravação `.m4a` para transcrição via OpenRouter STT (`transcriptAudio`). |
| `voiceCancelSpeech` | — | `true` | Interrompe imediatamente a fala atual e limpa a fila (barge-in). |
| `voiceSetState` | `phase`, `status?`, `caption?`, `error?` | `true` | Atualiza o estado visual (`idle`\|`listening`\|`thinking`\|`acting`\|`speaking`\|`approval`\|`error`) e legenda do orb. |
| `voiceSetApproval` | `clear?`, `turnId?`, `approvalId?`, `title?`, `detail?`, `allowVoiceConfirm?: boolean` | `true` | Exibe ou limpa o card **Aprovar / Negar** dentro do overlay de voz; quando `allowVoiceConfirm: true`, reabre microfone para frase explícita após TTS. Eventos retornam via `window.__zerithVoiceEvent(jsonString)`. |

### `getDeviceInfo` — forma do objeto

```json
{
  "native": true,
  "platform": "ios",
  "model": "iPhone",
  "machine": "iPhone16,1",
  "name": "iPhone de Marina",
  "systemName": "iOS",
  "systemVersion": "18.5",
  "appVersion": "1.0.0",
  "build": "1",
  "bundleId": "com.zerith.mobile",
  "locale": "pt_BR",
  "biometryAvailable": true,
  "biometryType": "faceId",
  "passcodeAvailable": true
}
```

Campos de autenticação do aparelho (adicionados em 1.1.0; `LAContext`):

- `biometryAvailable` (boolean): biometria utilizável agora —
  `canEvaluatePolicy(.deviceOwnerAuthenticationWithBiometrics)` (Face ID/Touch
  ID habilitado e inscrito, não bloqueado). No simulador sem Face ID
  configurado é `false`.
- `biometryType` (`"faceId"` | `"touchId"` | `"none"`): tipo de biometria
  **utilizável agora** — `"faceId"`/`"touchId"` somente quando
  `biometryAvailable == true`; `"none"` quando não há biometria utilizável
  (aparelho sem biometria, não inscrita ou bloqueada; pode ainda haver senha).
  Nunca é `"passcode"` aqui — `"passcode"` só aparece no sucesso de
  `authenticate`. Assim o app web pode habilitar o toggle com
  `biometryAvailable || passcodeAvailable` sem confundir hardware Face ID sem
  inscrição com biometria disponível.
- `passcodeAvailable` (boolean): existe senha do aparelho / autenticação do
  dono disponível — `canEvaluatePolicy(.deviceOwnerAuthentication)`.

O app web habilita o toggle "Bloqueio do app" quando
`isNative() && hasNativeBridge() && (biometryAvailable || passcodeAvailable)`;
com ambos `false` mostra explicação e desabilita. Os demais campos continuam
strings, exceto `native` (boolean). `name` é o nome do aparelho (o iOS pode
devolver apenas "iPhone" sem entitlement de nome); `machine` é o identificador
de hardware (`uname`).

### `authenticate` — contrato detalhado (1.1.0)

Requisição: `{ id, action: "authenticate", reason?: string }`.

- `reason` é opcional; é o texto exibido no prompt do sistema (Face ID/senha).
  O shell faz `trim`, limita a 180 caracteres e, se ausente/vazio, usa
  `"Desbloqueie o Zerith para continuar."`. Nunca é logado.
- Política: `LAContext.evaluatePolicy(.deviceOwnerAuthentication, ...)` —
  Face ID ou Touch ID com fallback automático para a senha do aparelho. O app
  web deve usar timeout de ~120 s na chamada (o prompt pode ficar aberto).
  **Exceção restrita:** se `canEvaluatePolicy(.deviceOwnerAuthentication)` for
  `false` (sem senha configurada — `passcodeNotSet`), mas
  `canEvaluatePolicy(.deviceOwnerAuthenticationWithBiometrics)` for `true`
  (biometria inscrita; caso típico do **Simulador iOS** com *Features → Face ID
  → Enrolled* e sem senha), o shell avalia
  `.deviceOwnerAuthenticationWithBiometrics` para que o Face ID/Touch ID
  funcione mesmo sem senha. Em aparelho real com biometria inscrita há senha,
  então a política principal é sempre `.deviceOwnerAuthentication`. Se nenhuma
  das duas estiver disponível → `unavailable`.
- Só uma autenticação por vez; chamada concorrente recebe `failed` com
  mensagem "Já existe uma autenticação em andamento.".
- O completion do LocalAuthentication é despachado para a main queue antes de
  responder ao bridge; o `LAContext` fica retido até o completion.

**Sucesso** — o objeto bruto enviado a `window.__zerithBridgeResolve(id, json)`
tem o envelope padrão **e** campos no topo (para leitores do objeto cru):

```json
{
  "ok": true,
  "biometryType": "faceId",
  "value": { "ok": true, "biometryType": "faceId" },
  "data":  { "ok": true, "biometryType": "faceId" }
}
```

`biometryType` no sucesso: `"faceId"`, `"touchId"` ou `"passcode"`.
`"passcode"` quando a biometria não estava utilizável antes do prompt
(`canEvaluatePolicy(.deviceOwnerAuthenticationWithBiometrics) == false`:
aparelho só com senha, biometria não inscrita ou bloqueada) — o sucesso só pode
ter vindo da senha do aparelho. Com biometria disponível, reporta o tipo do
contexto (`faceId`/`touchId`); se o usuário cair no fallback manual de senha, o
iOS não expõe qual método foi usado e mantemos o tipo da biometria. `"none"`
não ocorre em sucesso. Com o `callNative`/`settle` genérico do `bridge.ts`, a
Promise resolve para `{ok: true, biometryType}` (o `value`).

**Falha** — o `callNative` genérico rejeita com `BridgeError(code, message,
cancelled)`:

```json
{
  "ok": false,
  "biometryType": "faceId",
  "error": { "code": "cancelled", "message": "Autenticação cancelada." },
  "code": "cancelled",
  "message": "Autenticação cancelada.",
  "cancelled": true
}
```

`cancelled: true` só é incluído quando `code == "cancelled"`; `biometryType`
no erro é o tipo utilizável do contexto (`"faceId"` | `"touchId"` | `"none"`;
`"none"` se a biometria não estava disponível/inscrita). O wrapper do app web
ignora esse campo no erro (usa `"none"` no `NativeAuthResult`).

Mapeamento de `LAError` (e de `canEvaluatePolicy == false`) para `code`:

| `code` | Quando | Sugestão de UI no app web |
| --- | --- | --- |
| `cancelled` | `userCancel`, `systemCancel`, `appCancel`, `userFallback` (usuário/sistema cancelou ou interrompeu; ex.: botão Cancelar, chamada, app em background) | Silencioso: mantém a tela de bloqueio, sem mensagem de erro. |
| `unavailable` | `biometryNotAvailable`, `biometryNotEnrolled`, `biometryLockout`, `passcodeNotSet`, `invalidContext`, `notInteractive`, ou `canEvaluatePolicy(.deviceOwnerAuthentication) == false` | Mensagem amigável ("Autenticação indisponível…"), botão "Tentar novamente" e orientação para configurar Face ID/Touch ID/senha em Ajustes. |
| `denied` | `authenticationFailed` (biometria não reconhecida / autenticação recusada) | Mensagem amigável + "Tentar novamente". |
| `failed` | Qualquer outro erro (inclui chamada concorrente) | Mensagem genérica + "Tentar novamente". |

As mensagens de erro são em pt-BR e nunca incluem segredos. O app web pode
exibir a `message` recebida ou texto próprio.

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
- `kSecAttrAccessible` = **`kSecAttrAccessibleWhenUnlockedThisDeviceOnly`**
  (endurecido em 1.1.0: só legível com o aparelho desbloqueado; não sai do
  dispositivo, não entra em backup/iCloud). O app não roda turnos nem
  sincroniza em background; ao voltar do background o aparelho já está
  desbloqueado e a leitura funciona. Com o aparelho bloqueado o Keychain
  recusa a leitura (`keychain_error`) — o app web só lê credenciais em
  foreground.
- `kSecValueData` = UTF-8 da string
- `setSecret` = `SecItemUpdate`; se `errSecItemNotFound`, `SecItemAdd`.
  `deleteSecret` = `SecItemDelete` (idempotente). `getSecret` = `SecItemCopyMatching`.
- **Migração de itens antigos:** itens gravados por builds anteriores
  (acessibilidade `AfterFirstUnlock…`) são atualizados de forma best-effort
  para `WhenUnlockedThisDeviceOnly` no primeiro `read` bem-sucedido
  (`SecItemUpdate` só do atributo de acessibilidade; se o sistema recusar, a
  leitura continua válida) e em todo `write`. Um `deleteSecret` + `setSecret`
  (logout/pareamento) também regrava com a acessibilidade nova.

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
- O **escudo de privacidade nativo** (item 7) é acionado nos mesmos eventos,
  antes de o JS rodar: em `willResignActive`/`didEnterBackground` a janela
  opaca já cobre o app (inclusive o snapshot do app switcher); em
  `didBecomeActive` o escudo some (se a tela não estiver capturada) e o JS
  recebe `"active"`. O lock screen por Face ID/senha é do app web: ele deve
  montar o bloqueio em `"inactive"`/`"background"` (como já faz) e mantê-lo até
  `authenticate` ter sucesso em `"active"`; o shell não espera o lock screen
  para remover o escudo (não há flash porque o DOM já está bloqueado quando o
  app volta a ficar ativo).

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

## 7. Privacidade nativa: escudo de app switcher e captura de tela

Implementação: `PrivacyShield.swift` (`PrivacyShieldView` + `PrivacyShieldController`),
orquestrada pelo `AppModel` (`handleAppWillResignActive`,
`handleAppDidEnterBackground`, `handleAppDidBecomeActive`,
`refreshScreenCaptureState`). É 100% nativa — o app web não precisa fazer nada
e não há evento novo no bridge.

- **O que é:** uma `UIWindow` própria do app, com nível `UIWindow.Level.alert + 1`
  (acima de alerts, do `fullScreenCover` do scanner e do share sheet),
  preenchida com `ZerithPalette.obsidian` (#08090C, opaco — não é blur nem
  translúcido), o Z monocromático (`LaunchLogo`) e o texto discreto
  **"Zerith bloqueado"** (com ícone de cadeado, em `--label-secondary`). A
  janela não vira key window: teclado, foco e apresentação de alerts/share
  sheet continuam na janela principal quando o escudo está oculto. A janela é
  criada oculta (`prepare()`) já no `onAppear`/`didBecomeActive` e reutilizada;
  o primeiro `willResignActive` só alterna `isHidden`, para o snapshot já
  encontrar o escudo montado.
  O `topPresenter()` do `AppModel` exclui explicitamente a janela do escudo
  (`privacyShield.overlayWindow`), então alerts de JS, share sheet e popover do
  iPad são sempre apresentados na janela do WebView, nunca na do escudo.
- **Quando aparece:** sempre que `!isAppActive || isScreenCaptured`:
  - `willResignActive` (app switcher, central de controle, chamada, alerta do
    sistema, bloqueio…) → o escudo entra **antes** do snapshot do sistema; o
    app switcher nunca captura o conteúdo do Zerith;
  - `didEnterBackground` (reforço; idempotente);
  - `UIScreen.isCaptured == true` (espelhamento AirPlay/QuickTime ou gravação de
    tela) — inclusive enquanto o app está ativo; a tela inteira fica coberta
  enquanto a captura durar. O shell observa
  `UIScreen.capturedDidChangeNotification` (entrega na main via
  `.receive(on: DispatchQueue.main)`) e relê `isCaptured` da cena em primeiro
  plano (sem `UIScreen.main`, deprecado no iOS 16).
- **Quando some:** em `didBecomeActive`, imediatamente, desde que a tela não
  esteja capturada. O escudo **não** é uma tela de bloqueio de autenticação e
  não depende do `appLock`: com o bloqueio desligado, o app volta direto ao
  conteúdo; com o bloqueio ligado, o lock screen do app web (já montado em
  `inactive`/`background`) é o que aparece e pede `authenticate`.
- **Não há evento JS de "captured":** o overlay é nativo e cobre também o
  scanner/alerts. O JS continua recebendo apenas os eventos de ciclo de vida
  normais (`inactive`, `background`, `active`).
- **Privacidade do snapshot:** ao entrar em background o snapshot é do escudo
  opaco `#08090C` + Z + "Zerith bloqueado"; nenhum frame do WebView, teclado ou
  scanner é incluído. Ao voltar, o snapshot é descartado pelo sistema e o
  escudo some no `didBecomeActive`.

## 8. Navegação, links e conteúdo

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

## 9. Compatibilidade e versionamento

- `window.__ZERITH_NATIVE_VERSION__` = **`"1.1.0"`** (versão deste contrato;
  v1.2 do produto). Adições 1.1.0: ação `authenticate`; campos
  `biometryAvailable`/`biometryType`/`passcodeAvailable` em `getDeviceInfo`;
  escudo de privacidade nativo; Keychain
  `kSecAttrAccessibleWhenUnlockedThisDeviceOnly` (mesmas ações/chaves). Todas
  as mudanças são aditivas: um app web 1.0 continua funcionando (só não usa o
  bloqueio por biometria).
- Mudanças incompatíveis exigem nova versão do contrato + atualização dos dois
  lados (`apps/ios/Zerith` e `apps/ios/web/src/lib/bridge.ts`).
- O app web pode detectar ações ausentes: erro `unknown_action` é estruturado e
  não derruba o shell.
- Os nomes de ações em `NativeAction` (`bridge.ts`) e `handleBridgeMessage`
  (`AppModel.swift`) devem permanecer idênticos. `scripts/validate.py` verifica
  a presença de todas as ações no Swift e os marcadores do contrato nos dois
  documentos.

## 10. Roteiro de teste manual (simulador/aparelho)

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
9. **Autenticação (Face ID/Touch ID/senha):** no simulador, *Features → Face ID
   → Enrolled*; no app web, ligue "Bloqueio do app" em Ajustes → Segurança (o
   toggle só habilita com `biometryAvailable || passcodeAvailable`), bloqueie o
   app e desbloqueie: `authenticate` deve abrir o prompt; *Features → Face ID →
   Matching Face* → sucesso `{ok:true, biometryType:"faceId"}`; *Non-matching
   Face* algumas vezes → `denied`; *Cancel* → `cancelled` (o lock screen
   permanece, sem mensagem); numa máquina sem Face ID/senha configurada,
   `authenticate` responde `unavailable` e `getDeviceInfo` traz
   `biometryAvailable:false`, `passcodeAvailable:false`, `biometryType:"none"`.
   Em aparelho físico: Face ID → `"faceId"`; Touch ID → `"touchId"`; aparelho
   só com senha → `"passcode"`. Conferir que o texto do prompt é o `reason`
   enviado (ou o padrão "Desbloqueie o Zerith para continuar.") e que o
   `NSFaceIDUsageDescription` aparece em Ajustes → Zerith.
10. **Escudo de privacidade (app switcher):** com o app aberto (home/chat,
    scanner aberto ou alerta), pressione Home / abra o app switcher: o cartão
    do Zerith deve mostrar apenas o fundo #08090C + Z + "Zerith bloqueado";
    nenhum conteúdo do chat aparece. Ao voltar, o escudo some e (se o bloqueio
    estiver ligado) o lock screen do web pede autenticação.
11. **Escudo de privacidade (captura de tela):** inicie a gravação de tela no
    Centro de Controle (ou espelhe via AirPlay/QuickTime) com o app ativo: o
    app deve ficar coberto pelo escudo enquanto a captura durar; ao encerrar a
    captura, o conteúdo volta. Sem captura e com o app ativo, o escudo não
    aparece.
