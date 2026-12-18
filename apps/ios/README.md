# Zerith para iOS — app nativo (SwiftUI + WKWebView)

App iPhone/iPad do Zerith: um shell **nativo de verdade** em SwiftUI que embute o
app web (`apps/ios/web/dist`) num `WKWebView` e expõe as capacidades do iOS que
uma PWA não tem — **Keychain endurecido**, autenticação do aparelho (**Face ID /
Touch ID / senha** via `LocalAuthentication`), **escudo de privacidade** no app
switcher e contra captura de tela, hápticos, câmera/leitor de QR, share sheet,
deep link `zerith://`, ícone/launch screen nativos e ícone na Home. O CI
(`.github/workflows/ios.yml`) compila em runners macOS e entrega:

| Artefato | Conteúdo | Retenção |
| --- | --- | --- |
| `zerith-ios-ipa` | `dist/Zerith-unsigned.ipa` — app Release `iphoneos` **arm64**, com o bundle web embutido em `Web/`, **sem assinatura** | 30 dias |
| `zerith-ios-screenshots` | `docs/screenshots/ios/*.png` — screenshots reais de um iPhone no Simulador iOS (onboarding + demo/home) | 30 dias |
| `zerith-ios-build-logs` / `zerith-ios-simulator-logs` | logs do `xcodebuild` quando algo falha | 7 dias |

> **O IPA é intencionalmente não assinado.** O iOS só instala apps assinados com
> um certificado e um provisioning profile seus. O CI não usa segredos nem
> certificados; você assina o artefato com Sideloadly, AltStore/SideStore,
> Feather ou Xcode antes de instalar. Veja [Como assinar e instalar](#como-assinar-e-instalar-o-ipa).

O contrato JS ⇄ Swift está em [`BRIDGE.md`](BRIDGE.md) (fonte única para o shell
e para `apps/ios/web/src/lib/bridge.ts`). O contrato da API/gateway é
[`docs/mobile-protocol.md`](../../docs/mobile-protocol.md); as extensões de
segurança v1.2 (bloqueio do app, dispositivos) estão em
[`docs/mobile-extensions.md`](../../docs/mobile-extensions.md).

---

## 1. Arquitetura do shell

```text
┌──────────────────────────── Zerith.app (SwiftUI) ────────────────────────────┐
│ ZerithApp (@main)                                                            │
│   └─ AppShellView ── fundo obsidiana #08090C, ignoresSafeArea                │
│        ├─ SplashView (UX nativa, some no didFinish)  ── Image("LaunchLogo")   │
│        ├─ WebView (UIViewRepresentable) ── WKWebView (criada uma vez)         │
│        │      zerithapp://localhost/index.html  [+ "?demo=1" se --demo]     │
│        │      ↑ servido por BundleSchemeHandler (WKURLSchemeHandler) a partir │
│        │        de Zerith.app/Web/  (ES modules do Vite exigem origem própria)│
│        │      window.__ZERITH_NATIVE__ = true (documentStart)                 │
│        │      window.webkit.messageHandlers.zerith ⇄ window.__zerithBridgeResolve
│        ├─ LoadErrorView (só se o bundle web faltar/falhar)                    │
│        ├─ .fullScreenCover → QRScannerView (AVFoundation)                     │
│        └─ PrivacyShieldController ── UIWindow própria (nível alert+1, opaca)  │
│               #08090C + Z monocromático + "Zerith bloqueado"                  │
│               visível em willResignActive/didEnterBackground e isCaptured     │
│                                                                               │
│ AppModel (ObservableObject): WKScriptMessageHandler + WKNavigationDelegate    │
│   + WKUIDelegate · deep links · ciclo de vida · share/openUrl · LAContext     │
│   + escudo de privacidade (app inativo / UIScreen.isCaptured)                 │
│ KeychainStore (Security.framework) · WeakScriptMessageHandler (sem ciclo)     │
│ BundleSchemeHandler (WKURLSchemeHandler → Zerith.app/Web/)                    │
└───────────────────────────────────────────────────────────────────────────────┘
        ▲ fetch/SSE HTTPS (Bearer do dispositivo; CORS)          │ zerith://pair?…
        │                                                        │
   gateway na nuvem (HTTPS) ◄──── long-poll ──── PC (zerith mobile serve)
```

O que é **nativo** (fica no shell):

- **Keychain** (`kSecClassGenericPassword`, service `com.zerith.mobile`,
  **`kSecAttrAccessibleWhenUnlockedThisDeviceOnly`**) para `deviceToken`,
  `gatewayUrl`, metadados do dispositivo. Nada de segredo em `UserDefaults`.
  Itens antigos são migrados de forma best-effort no primeiro acesso.
- **Autenticação do aparelho** (`LocalAuthentication`, `LAContext`): ação de
  bridge `authenticate({reason?})` com `evaluatePolicy(.deviceOwnerAuthentication)`
  — Face ID/Touch ID com fallback para a senha do aparelho; resposta
  `{ok:true, biometryType:"faceId|touchId|passcode"}` ou erro
  `cancelled|unavailable|denied|failed`. `getDeviceInfo` informa
  `biometryAvailable`, `biometryType` e `passcodeAvailable`. O lock screen em si
  é a UI do app web; o shell só autentica. `NSFaceIDUsageDescription` no
  `Info.plist`.
- **Escudo de privacidade** (`PrivacyShield.swift`): `UIWindow` própria acima de
  tudo (inclusive scanner/alerts/share sheet) com superfície **opaca** `#08090C`,
  Z monocromático e o texto discreto "Zerith bloqueado"; aparece em
  `willResignActive`/`didEnterBackground` e enquanto `UIScreen.isCaptured`
  (espelhamento/gravação de tela), e some ao voltar a ativo. Protege o snapshot
  do app switcher e não depende do `appLock` (não prende o usuário).
- **Hápticos** (`UIImpactFeedbackGenerator`, `UINotificationFeedbackGenerator`,
  `UISelectionFeedbackGenerator`).
- **Leitor de QR** com `AVCaptureSession` + `AVCaptureMetadataOutput` numa
  `DispatchQueue` serial própria; permissão via `AVCaptureDevice.requestAccess`
  + `NSCameraUsageDescription`; UI nativa em `fullScreenCover` (título, mira,
  linha de varredura, botão fechar, estados de permissão negada / câmera
  indisponível com "Abrir Ajustes").
- **Share sheet** (`UIActivityViewController`, popover ancorado no iPad).
- **Abertura de links externos** no Safari/app padrão (`UIApplication.shared.open`)
  — o WebView nunca navega para fora do bundle local.
- **Servidor de bundle embutido** (`BundleSchemeHandler`, `WKURLSchemeHandler`):
  serve `Zerith.app/Web/` em `zerithapp://localhost/...` com MIME types
  explícitos, `nosniff` e contenção de caminho (`..`, `%2e%2e`, symlinks fora da
  pasta Web → 404). **Não** usamos `loadFileURL`: o bundle do Vite é ESM
  (`<script type="module">` + imports relativos) e o WKWebView não executa
  module scripts a partir de `file://` (origem opaca) — a tela ficaria em
  branco. É a mesma solução do Capacitor (`capacitor://localhost`). Nenhum
  servidor HTTP local é iniciado; tudo continua embutido no app.
- **Deep link** `zerith://pair?d=…` e `zerith://pair?url=…&code=…`: o shell só
  entrega a URL crua ao JS (`window.__zerithDeepLink`), com fila para cold start.
- **Ciclo de vida** (`active`/`inactive`/`background`) → `window.__zerithNativeLifecycle`,
  com o escudo de privacidade entrando antes do snapshot em `willResignActive`.
- **Splash/launch screen** nativos: `UILaunchScreen` (fundo `LaunchBackground`
  #08090C + `LaunchLogo`), seguido de um `SplashView` idêntico que some (fade)
  no `didFinish` — sem flash branco e sem bloquear o carregamento.
- **Ícone** 1024×1024 opaco (RGB, sem alpha) no idioma do **Zerith Desktop**:
  fundo obsidiana `#08090C`, hairline sutil, tile branco arredondado (~68% do
  canvas) e o Z escuro (#08090C) da marca; sem gradiente, glow ou azul decorativo. Gerado
  por `scripts/make_icon.py` (só Pillow). O `LaunchLogo` repete o tile/Z em RGB
  opaco sobre `#08090C` (casa com o `LaunchBackground`).
- **Tratamento de falhas**: processo de conteúdo morto →
  `webViewWebContentProcessDidTerminate` recarrega o bundle; falha de carga →
  `LoadErrorView` com "Tentar novamente"; `alert/confirm/prompt` de JS →
  `UIAlertController`; ação de bridge desconhecida → erro estruturado, sem crash.

O que é **web** (não é editado pelo shell): toda a UI, rotas, onboarding,
pareamento, home, chat/SSE, demo, markdown, temas, acessibilidade de conteúdo,
preferências. O shell não injeta CSS nem lógica de UI; injeta apenas os globais
de detecção (`window.__ZERITH_NATIVE__`, `__ZERITH_DEMO__`, versões) listados em
[`BRIDGE.md`](BRIDGE.md).

### Carregamento e ciclo de vida

1. Launch screen do sistema (obsidiana + logo) → `SplashView` (mesma arte).
2. `AppModel.loadWebApp()` localiza a pasta `Web/` no bundle, monta
   `zerithapp://localhost/index.html` (ou `...?demo=1`) e chama
   `webView.load(URLRequest(url:))`; o `BundleSchemeHandler` registrado na
   `WKWebViewConfiguration` serve os arquivos de `Zerith.app/Web/`.
3. Em `documentStart`, o shell injeta os globais de detecção/versão/demo.
4. `didFinish` → `isWebReady = true` (splash faz fade), entrega deep link
   pendente, avisa `lifecycle("active")`.
5. O app web chama `appReady` (opcional, recomendado) e lê o Keychain com
   `getSecret` para decidir onboarding × home.
6. Background → o **escudo de privacidade** entra antes do snapshot do app
   switcher; `window.__zerithNativeLifecycle("inactive")` em `willResignActive`
   e `"background"` em `didEnterBackground`; o app web pausa polling/SSE e monta
   o lock screen se o bloqueio estiver ligado. Ao voltar, `didBecomeActive`
   remove o escudo (se a tela não estiver capturada) e envia `"active"`; o lock
   screen do web só sai depois de `authenticate` ter sucesso. (Não há execução
   em background nem push notifications: o iOS suspende o WebView.)

> **Por que não `loadFileURL` (como o brief sugeria)?** Testes e relatos
> consistentes mostram que o WKWebView termina a navegação de uma página
> carregada por `loadFileURL` mas não executa `<script type="module" src="...">`:
> o fetch do módulo falha na origem opaca `file://`, mesmo com
> `allowingReadAccessTo` cobrindo a pasta. O build do Vite (`base: './'`) emite
> exatamente esse padrão (`<script type="module" crossorigin>` + imports entre
> chunks). Por isso o bundle é servido por `WKURLSchemeHandler` em
> `zerithapp://localhost`, o que preserva os módulos, `localStorage` e o
> `fetch` HTTPS para o gateway (CORS `*`). O `Web/` continua sendo uma pasta
> copiada para dentro do app; `file://` não é usado em nenhum momento.

### Decisões de implementação (para revisão)

- **Swift 5 language mode** (`SWIFT_VERSION = 5.0`, `SWIFT_STRICT_CONCURRENCY =
  minimal`) compilado pelo Swift 6 do Xcode 16 — evita erros de concorrência
  estrita sem abrir mão de nada; todo o estado do `AppModel` é mutado na main
  thread. A câmera roda em fila serial própria (`sessionQueue`).
- **Sem ciclo de retenção**: `WKUserContentController` retém um
  `WeakScriptMessageHandler` (proxy), que guarda `AppModel` fracamente;
  `AppModel` retém a `WKWebView`. Callbacks de câmera usam `[weak self]`.
- **`WKWebView` criada uma única vez** em `AppModel.init` (não é recriada em
  atualizações do SwiftUI); `WebView.makeUIView` devolve essa instância.
- **Sem dependências externas Swift** (nem SPM/CocoaPods): só Foundation,
  SwiftUI, UIKit, WebKit, AVFoundation, Security, LocalAuthentication,
  UserNotifications, Darwin (frameworks do sistema, autolink pelo `import`).
- **Autenticação na main thread, sem prender o JS**: `handleBridgeMessage` roda
  na main; `LAContext.evaluatePolicy(.deviceOwnerAuthentication)` é chamado ali
  e o completion (`Error?` pode chegar em outra fila) é despachado com
  `DispatchQueue.main.async` antes de `__zerithBridgeResolve`. O `LAContext` é
  retido pelo closure até o completion; um flag `isAuthenticating` impede dois
  prompts simultâneos. O `reason` é trim/limitado a 180 chars e nunca é logado.
- **Escudo de privacidade em janela própria**: `PrivacyShieldController` cria
  uma `UIWindow(windowScene:)` com `windowLevel = UIWindow.Level.alert.rawValue + 1`
  e um `UIHostingController(rootView: PrivacyShieldView())`. Fica acima do
  `fullScreenCover` do scanner, dos alerts e do share sheet; não chama
  `makeKeyAndVisible` (a janela principal continua key → teclado/foco e
  `topPresenter()` seguem corretos). Visibilidade =
  `!isAppActive || isScreenCaptured`; `UIScreen.isCaptured` é lido da cena em
  primeiro plano (sem `UIScreen.main`, deprecado no iOS 16) e reavaliado em
  `UIScreen.capturedDidChangeNotification`.
- **JS injetado com escape seguro**: `id`, URL de deep link e o JSON de resposta
  passam por `JSONSerialization` (`jsStringLiteral`); o JSON de resposta é
  validado (`isValidJSONObject`) antes de virar string. `U+2028/U+2029` são
  escapados. Nada de interpolar entrada do usuário diretamente no script.
- **Sem `print`/logs** no shell: o corpo das mensagens pode conter o token.
- **Bundle por `WKURLSchemeHandler`** em vez de `loadFileURL` (ver nota acima):
  origem própria `zerithapp://localhost`; o handler é guardado forte no
  `AppModel` e registrado na configuração antes de criar a `WKWebView`. O
  JavaScript da página não tem acesso a `file://` (sem
  `allowFileAccessFromFileURLs`/`allowUniversalAccessFromFileURLs`) e só
  alcança arquivos dentro de `Web/`.

### Privacidade e ATS

`Info.plist` (versionado em `Zerith/Info.plist`):

- `NSAppTransportSecurity`: `NSAllowsArbitraryLoads = false`; `NSAllowsLocalNetworking = true`;
  `NSExceptionDomains.localhost.NSExceptionAllowsInsecureHTTPLoads = true`.
  **Produção usa somente HTTPS** (o gateway na nuvem). As exceções existem só
  para desenvolvimento local (gateway HTTP em `localhost`, ex.: simulador).
  HTTP para IP de LAN pode ser bloqueado pelo ATS; para testes em LAN use
  `https://` ou rode o gateway no próprio Mac com `localhost`.
- `NSLocalNetworkUsageDescription` (prompt de rede local do iOS 14+ aparece só
  se o app tentar alcançar a rede local).
- `NSCameraUsageDescription` (usada apenas quando o usuário toca em "Escanear QR").
- `NSFaceIDUsageDescription` = "O Zerith usa Face ID para desbloquear o app e
  proteger suas aprovações." (exigida pelo iOS para qualquer uso de Face ID via
  `LocalAuthentication`; sem ela o sistema encerra o app ao apresentar o
  prompt). Touch ID e senha do aparelho não têm chave própria.
- `ITSAppUsesNonExemptEncryption = false` (só TLS padrão do sistema).
- `CFBundleURLTypes` registra o scheme `zerith`.
- `UIUserInterfaceStyle = Dark` + status bar `UIStatusBarStyleLightContent`
  (chrome nativo sempre escuro; o app web ainda pode alternar o tema do
  conteúdo com `data-theme`).
- `UIRequiresFullScreen = false`, orientações: iPhone portrait + landscape L/R;
  iPad todas as quatro (requisito de multitasking). `TARGETED_DEVICE_FAMILY = "1,2"`.
- `UILaunchScreen` = `LaunchBackground` + `LaunchLogo`.
- Sem `NSAllowsArbitraryLoadsInWebContent`, sem desligar a segurança do WebKit
  (não usamos `allowUniversalAccessFromFileURLs`/`allowFileAccessFromFileURLs`).
  O bundle é servido em `zerithapp://localhost`; chamadas `fetch`/SSE ao
  gateway HTTPS são cross-origin e seguem CORS (o gateway responde
  `Access-Control-Allow-Origin: *`, que aceita a origem `zerithapp://localhost`
  desde que não se use `credentials: include`).

### Segurança do app (v1.2): Face ID/senha, escudo e Keychain

Implementação nativa em `AppModel.swift` (`handleAuthenticate`, `biometryInfo`,
`handleAppWillResignActive`/`handleAppDidEnterBackground`/`handleAppDidBecomeActive`,
`refreshScreenCaptureState`), `PrivacyShield.swift` e `KeychainStore.swift`.
Contrato detalhado em [`BRIDGE.md`](BRIDGE.md#7-privacidade-nativa-escudo-de-app-switcher-e-captura-de-tela)
e [`BRIDGE.md`](BRIDGE.md#authenticate--contrato-detalhado-110).

**Bloqueio do app (`authenticate`).** O toggle "Bloqueio do app" e o lock
screen são do app web; o shell só executa a autenticação do aparelho:

- `LAContext.evaluatePolicy(.deviceOwnerAuthentication, localizedReason:)`:
  Face ID/Touch ID com fallback automático para a senha do aparelho (funciona
  em aparelho só com senha, sem biometria). `reason` vem do web (opcional;
  padrão "Desbloqueie o Zerith para continuar."), limitado a 180 caracteres.
  **Exceção restrita:** se `canEvaluatePolicy(.deviceOwnerAuthentication)` for
  `false` (sem senha configurada) mas houver biometria inscrita
  (`canEvaluatePolicy(.deviceOwnerAuthenticationWithBiometrics) == true` —
  típico do Simulador com *Features → Face ID → Enrolled*), o shell avalia
  `.deviceOwnerAuthenticationWithBiometrics`. Em aparelho real com Face ID/Touch
  ID inscrito há senha, e a política principal é sempre usada; sem nenhuma das
  duas → `unavailable`.
- Sucesso → `{ok:true, biometryType:"faceId"|"touchId"|"passcode"}` (envelope
  `value`/`data` + campos no topo). `"passcode"` quando a biometria não estava
  utilizável antes do prompt (aparelho só com senha, biometria não inscrita ou
  bloqueada — o sucesso só pode ter vindo da senha); com biometria disponível
  reporta `faceId`/`touchId` (se o usuário cair no fallback manual de senha, o
  iOS não expõe qual método foi usado e mantemos o tipo da biometria).
  `"none"` nunca é sucesso.
- Falha → `{ok:false, error:{code,message}, code, message, cancelled?:true,
  biometryType}`. Códigos: `cancelled` (usuário/sistema cancelou — o web mantém
  o lock em silêncio), `unavailable` (sem biometria/senha configurada, biometria
  bloqueada, sem interação, `canEvaluatePolicy == false`), `denied`
  (`authenticationFailed` — não reconhecido), `failed` (outros, inclusive
  chamada concorrente). Mensagens em pt-BR; o web pode exibir a `message` ou
  texto próprio. Nada de segredo em log.
- `getDeviceInfo` ganhou `biometryAvailable` (biometria utilizável agora),
  `biometryType` (`"faceId"`/`"touchId"` **somente** quando `biometryAvailable`
  é `true`; `"none"` quando não há biometria utilizável — hardware sem
  inscrição, biometria bloqueada ou aparelho sem biometria) e
  `passcodeAvailable` (`canEvaluatePolicy(.deviceOwnerAuthentication)` —
  existe senha do aparelho). O web habilita o toggle com
  `biometryAvailable || passcodeAvailable`; no
  simulador sem Face ID/senha ambos são `false` (habilite em *Features → Face
  ID → Enrolled* para testar; `passcodeAvailable` também fica `true` quando o
  simulador tem senha).
- O shell **não** guarda o estado do `appLock` nem decide quando pedir
  autenticação — isso é do app web (`zerith.appLock` + lock screen). O shell
  apenas fornece a biometria/senha e o escudo de privacidade.

**Escudo de privacidade (app switcher + captura de tela).**

- View `PrivacyShieldView`: `ZStack` com `ZerithPalette.obsidian` ocupando a
  tela inteira (`ignoresSafeArea`, cor `#08090C` **opaca**), `Image("LaunchLogo")`
  112 pt (o Z monocromático, o mesmo do ícone/launch) e, abaixo, um cadeado
  discreto + `"Zerith bloqueado"` em `ZerithPalette.labelSecondary`; acessível
  como "Zerith bloqueado".
- Janela `UIWindow` própria, nível `alert + 1`, na cena ativa; reutilizada e
  **pré-criada oculta** (`privacyShield.prepare()` no `onAppear`/
  `refreshScreenCaptureState`) para que o primeiro `willResignActive` só
  alterne `isHidden` — o snapshot do app switcher já encontra o escudo montado.
  `isHidden = false` para mostrar e `true` para esconder. Não é key window.
  O `topPresenter()` exclui `privacyShield.overlayWindow` e prioriza
  `webView.window` — alerts de JS, share sheet e popover do iPad são sempre
  apresentados na janela principal, nunca na do escudo.
- Visível quando `!isAppActive || isScreenCaptured`:
  - `willResignActive` → `isAppActive = false` → escudo visível **antes** do
    snapshot do sistema (app switcher/central de controle/chamada/bloqueio);
  - `didEnterBackground` → reforça o escudo e avisa o JS (`"background"`);
  - `UIScreen.isCaptured` → espelhamento (AirPlay/QuickTime) ou gravação de
    tela: escudo enquanto a captura durar, mesmo com o app ativo; reavaliado em
  `UIScreen.capturedDidChangeNotification` (entrega na main via
  `.receive(on: DispatchQueue.main)`) e no `onAppear`/`didBecomeActive`;
  - `didBecomeActive` → `isAppActive = true`; se não capturada, o escudo some
    imediatamente e o JS recebe `"active"`; se capturada, continua.
- O escudo **não autentica** e não depende do `appLock`: com o bloqueio
  desligado, o app volta direto ao conteúdo; com o bloqueio ligado, o lock
  screen do web (montado em `inactive`/`background`) aparece por baixo e pede
  `authenticate`. Não há evento JS de "captured" — o overlay é 100% nativo.
- Limitação conhecida: capturas feitas pelo próprio sistema (ex.: screenshot
  físico) podem incluir o instante anterior; o escudo cobre o app em
  espelhamento/gravação declarados via `isCaptured`, é o mecanismo suportado
  pelo iOS para esse caso.

**Keychain endurecido.**

- `kSecAttrAccessibleWhenUnlockedThisDeviceOnly` em todo `SecItemAdd` e
  `SecItemUpdate` (`KeychainStore.accessible`): o item só é legível com o
  aparelho desbloqueado e não sai do dispositivo (sem backup local/iCloud).
- O app não executa turnos/polling em background; ao voltar do background o
  aparelho já está desbloqueado e `getSecret` funciona. Com o aparelho
  bloqueado, o Keychain recusa a leitura (`keychain_error`) — o app web só lê
  credenciais em foreground.
- **Migração:** `read` bem-sucedido faz `SecItemUpdate` best-effort apenas do
  atributo de acessibilidade em itens antigos (`AfterFirstUnlock…`); se o
  sistema recusar, a leitura continua válida e o próximo `write` regrava com a
  acessibilidade nova. Não há perda de token no upgrade.

### Acessibilidade

- O conteúdo é o app web (HTML semântico/ARIA, foco, contraste, `prefers-reduced-motion`
  são responsabilidade de `apps/ios/web`). O shell não bloqueia zoom: não
  mexemos em `user-scalable`/`maximum-scale` do webview nem desligamos o pinch
  do `UIScrollView`; o `index.html` do web usa `viewport-fit=cover`.
- O `WKWebView` ocupa a tela inteira (`ignoresSafeArea`) e o web trata
  `env(safe-area-inset-*)`; o `contentInsetAdjustmentBehavior` é `.never` para
  não somar inset nativo ao CSS.
- VoiceOver: o splash é um elemento rotulado "Zerith"; botões nativos do
  scanner ("Fechar leitor de QR Code", "Abrir Ajustes", "Fechar") e do erro têm
  rótulos/descrições; `alert/confirm/prompt` usam o `UIAlertController` (que o
  VoiceOver lê). Dentro do WebView o VoiceOver depende da marcação do app web.
- A linha animada do scanner é desligada com "Reduzir movimento"
  (`accessibilityReduceMotion`); hápticos são opcionais e controlados pelo web.
- Toque longo: `allowsLinkPreview = false` evita o "peek" de links; seleção de
  texto/callout é definida pelo CSS do web.

---

## 2. Estrutura de arquivos

```text
apps/ios/
├── project.yml                      # especificação XcodeGen (fonte do .xcodeproj)
├── README.md                        # este arquivo
├── BRIDGE.md                        # contrato JS ⇄ Swift (congelado)
├── .gitignore                       # ignora Web/, xcodeproj, build, dist…
├── scripts/
│   ├── make_icon.py                 # gera AppIcon (RGB opaco) + LaunchLogo (RGB, fundo #08090C) + Contents.json — monocromático
│   ├── sync_web.py                  # copia web/dist → Zerith/Web (valida/normaliza caminhos)
│   ├── select_simulator.py          # escolhe o melhor iPhone disponível (simctl JSON → UDID)
│   ├── capture_screenshots.sh       # macOS: boot/install/launch/screenshot (onboarding, demo, deep link)
│   ├── package_ipa.sh               # macOS: valida o .app e empacota Payload/ → IPA unsigned
│   └── validate.py                  # validação estática local (sem Xcode): plist/YAML/JSON/PNG/Swift/scripts
├── web/                             # app React/TS (outro agente; o shell NÃO edita)
│   ├── src/…  dist/…                # build Vite com base './' → dist/index.html + dist/assets/*
└── Zerith/
    ├── ZerithApp.swift              # @main SwiftUI App + .onOpenURL
    ├── AppShellView.swift           # layout, splash, erro, fullScreenCover do scanner, lifecycle + captura de tela
    ├── AppModel.swift               # WKWebView, bridge (authenticate/LAContext), deep link, ciclo de vida, share/openUrl, badge, escudo
    ├── PrivacyShield.swift          # escudo de privacidade: UIWindow (nível alert+1) opaca #08090C + Z + "Zerith bloqueado"
    ├── BundleSchemeHandler.swift    # WKURLSchemeHandler: serve Web/ em zerithapp://localhost (ES modules)
    ├── KeychainStore.swift          # Keychain (Security.framework), WhenUnlockedThisDeviceOnly + migração de itens antigos
    ├── QRScannerView.swift          # SwiftUI + ScannerViewController (AVFoundation)
    ├── Info.plist                   # ATS, câmera, Face ID (NSFaceIDUsageDescription), URL scheme, launch screen, orientação, status bar
    ├── Assets.xcassets/
    │   ├── AppIcon.appiconset/      # 18 PNGs (20…1024, iPhone/iPad/marketing) + Contents.json — RGB sem alpha
│   ├── LaunchLogo.imageset/     # 220/440/660 px RGB opaco: fundo #08090C + tile branco/Z escuro (#08090C)
│   ├── AccentColor.colorset/    # branco #FFFFFF (acento monocromático no dark)
    │   └── LaunchBackground.colorset/  # obsidiana #08090C
    └── Web/                         # GERADO: cópia de web/dist (não versionado; criado no build)
```

Arquivos gerados/ignorados (`apps/ios/.gitignore`): `Zerith/Web/`,
`Zerith.xcodeproj/`, `build/`, `dist/`, `web/dist/`, `web/node_modules/`, `*.ipa`.
O `.xcodeproj` **não é versionado**: é sempre gerado por `xcodegen generate` a
partir de `project.yml` (localmente e no CI). O plano B do CI, caso o Homebrew
falhe, é baixar a release oficial pinada do XcodeGen (2.49.1) e usá-la — ambos
os caminhos estão no workflow.

---

## 3. Como gerar e rodar localmente (macOS + Xcode)

Pré-requisitos: macOS com Xcode 16+ (Xcode 15 também deve funcionar; o alvo é
iOS 16.0), XcodeGen (`brew install xcodegen`), Node.js 22+ e Python 3 (o
`sync_web.py` usa só a stdlib).

```bash
# 1) build do app web (gera apps/ios/web/dist com assets relativos)
cd apps/ios/web
npm ci                 # ou: npm install
npm run build
cd ../../..

# 2) embute o bundle no app (copia dist → apps/ios/Zerith/Web)
python3 apps/ios/scripts/sync_web.py

# 3) gera o projeto Xcode
cd apps/ios
xcodegen generate
open Zerith.xcodeproj
```

No Xcode: scheme **Zerith**, escolha um simulador iPhone e Run. Para rodar num
iPhone físico, selecione seu **Team** em *Signing & Capabilities* (o projeto não
fixa `DEVELOPMENT_TEAM`) e, se o bundle id `com.zerith.mobile` já estiver em uso
na sua conta, troque por um seu (veja [Como trocar bundle id, ícone e versão](#como-trocar-bundle-id-ícone-e-versão)).

Linha de comando (simulador):

```bash
xcodebuild -project apps/ios/Zerith.xcodeproj -scheme Zerith -configuration Debug \
  -sdk iphonesimulator -destination 'platform=iOS Simulator,name=iPhone 16' \
  -derivedDataPath apps/ios/build/local build

xcrun simctl boot "iPhone 16" 2>/dev/null || true
open -a Simulator
xcrun simctl install booted apps/ios/build/local/Build/Products/Debug-iphonesimulator/Zerith.app
xcrun simctl launch booted com.zerith.mobile            # onboarding (limpo)
xcrun simctl launch booted com.zerith.mobile --demo     # home em modo demo
```

> O nome do simulador varia com o Xcode instalado (`iPhone 16`, `iPhone 16 Pro`,
> `iPhone 17`…). `xcrun simctl list devices available` mostra os disponíveis. O
> simulador **não tem câmera**: `scanQR` responde `unavailable` e mostra a tela
> nativa explicativa; teste o QR em aparelho físico.

Build de IPA não assinado localmente (idêntico ao CI):

```bash
xcodebuild -project apps/ios/Zerith.xcodeproj -scheme Zerith -configuration Release \
  -sdk iphoneos -destination 'generic/platform=iOS' -derivedDataPath apps/ios/build/device \
  CODE_SIGNING_ALLOWED=NO CODE_SIGNING_REQUIRED=NO CODE_SIGN_IDENTITY="" DEVELOPMENT_TEAM="" build

bash apps/ios/scripts/package_ipa.sh \
  apps/ios/build/device/Build/Products/Release-iphoneos/Zerith.app \
  dist/Zerith-unsigned.ipa
```

O `package_ipa.sh` valida o bundle antes de empacotar: `Info.plist` (bundle id,
scheme `zerith`, câmera, ATS sem `NSAllowsArbitraryLoads`, launch screen),
`Assets.car`, `Web/index.html` + JS, executável Mach-O arm64 (`file`/`lipo`) e
status de assinatura; depois monta `Payload/Zerith.app` e zipa o IPA, exibindo
tamanho e SHA-256.

### Customizar o shell

- **Orientação**: `UISupportedInterfaceOrientations` (iPhone) e
  `UISupportedInterfaceOrientations~ipad` no `Info.plist`. Para travar em
  portrait, remova as entradas landscape do iPhone.
- **Só iPhone**: `TARGETED_DEVICE_FAMILY: "1"` em `project.yml` (e remova
  `UISupportedInterfaceOrientations~ipad` se quiser); para manter iPad, os
  ícones iPad já estão no catálogo.
- **Nome exibido**: `CFBundleDisplayName` no `Info.plist` (e `PRODUCT_NAME`/nome
  do target em `project.yml`, se quiser renomear o app/binário).
- **Cores nativas**: `ZerithPalette.obsidian` em `AppShellView.swift`,
  `LaunchBackground.colorset` e `scripts/make_icon.py` para a arte. O chrome
  nativo segue o desktop no dark: obsidiana `#08090C`, tinta `#F1F3F7`/
  `#A4ACB9` e acento branco (`ZerithPalette.accent`, `AccentColor`), com sombras
  neutras no scanner — **sem azul hardcoded**. O `LaunchBackground` deve
  continuar #08090C para casar com o `SplashView`.
- **Mensagens nativas** (splash/erro/scanner): textos em `AppShellView.swift` e
  `QRScannerView.swift` (pt-BR; o app web é o app em si).

---

## 4. Pipeline de CI — `.github/workflows/ios.yml`

### Disparo

- **`workflow_dispatch`**: manual (Actions → *iOS — IPA não assinado + screenshots*
  → *Run workflow* → escolha a branch). Funciona em qualquer branch.
- **`push`** apenas nas branches `feat/ios-app`, `feat/ios-mobile`, `feat/ios-*`
  e `ios/**`, e somente se o push tocar em `apps/ios/**`,
  `.github/workflows/ios.yml` ou `docs/mobile-protocol.md`. Push em `main` ou em
  branches não relacionadas **não** dispara (evita duplicar CI).
- `permissions: contents: read`; `concurrency` por branch com
  `cancel-in-progress: true` (push novo cancela build antigo); sem segredos.

### Job `build-ipa` (macOS 15)

1. Checkout; diagnóstico (`sw_vers`, `xcode-select -p`, `xcodebuild -version`,
   `xcrun simctl list runtimes`).
2. `actions/setup-node@v4` com Node 22 e cache npm **condicionado** à existência
   de `apps/ios/web/package-lock.json` (`hashFiles`); instalação usa `npm ci` se
   houver lockfile, senão `npm install`.
3. `npm run build` em `apps/ios/web` (Vite → `dist/index.html` + `dist/assets/*`
   com `base: './'`).
4. `python3 apps/ios/scripts/sync_web.py` → `apps/ios/Zerith/Web` (cópia limpa;
   valida `index.html`; normaliza `/assets/...` → `./assets/...` em HTML/CSS por
   segurança; avisa se sobrar caminho absoluto em JS). O bundle é servido em
   `zerithapp://localhost`, então caminhos absolutos `/assets/...` também
   resolveriam; manter relativo (`base: './'`) garante portabilidade para
   preview HTTP/file:// e PWA.
5. XcodeGen: usa o do runner se existir; senão `brew install xcodegen`; se o
   brew falhar, baixa a release oficial pinada `2.49.1` (`xcodegen.zip`).
6. `xcodegen generate --spec project.yml` em `apps/ios` → `Zerith.xcodeproj`.
7. `xcodebuild` Release `iphoneos`, `-destination 'generic/platform=iOS'`,
   `-derivedDataPath apps/ios/build/device`, com `CODE_SIGNING_ALLOWED=NO`,
   `CODE_SIGNING_REQUIRED=NO`, `CODE_SIGN_IDENTITY=""`, `DEVELOPMENT_TEAM=""`.
   O log vai para `apps/ios/build/logs/xcodebuild-device.log`; em falha, as
   últimas 220 linhas vão para o log do job e o artefato `zerith-ios-build-logs`.
8. `scripts/package_ipa.sh` valida o `.app`, empacota `Payload/Zerith.app` em
   `dist/Zerith-unsigned.ipa` e registra SHA-256/tamanho.
9. Upload do artefato **`zerith-ios-ipa`** (30 dias) e resumo no
   `$GITHUB_STEP_SUMMARY` com tabela (bundle id, versão/build, arquitetura, IPA,
   SHA-256, tamanho) e instruções de assinatura (Sideloadly, AltStore, Feather,
   Xcode).

### Job `screenshots` (macOS 15, roda DEPOIS do IPA, best-effort)

Roda **depois** do `build-ipa` (`needs: build-ipa`): o runner macOS atende
primeiro o IPA, que é compilado, validado, empacotado e enviado como artefato;
só então o job de screenshots começa (com o mesmo checkout/build web/XcodeGen).
Assim o IPA nunca fica preso na fila atrás do simulador (em contas com limite
de runners macOS, o `build-ipa` é o primeiro a rodar). Se o `build-ipa` falhar,
o job de screenshots é pulado — o contrário não acontece: falha no simulador
**não** afeta o IPA já publicado. Passos:

1. Build Debug `iphonesimulator`, `-destination 'generic/platform=iOS Simulator'`.
   Tenta primeiro assinatura ad-hoc padrão do simulador; se falhar, repete com
   `CODE_SIGNING_ALLOWED=NO`.
2. `scripts/capture_screenshots.sh`:
   - escolhe um iPhone disponível via `xcrun simctl list devices available -j`
     + `scripts/select_simulator.py` (runtime iOS mais novo; prefere iPhone 16
     Pro/16/17 Pro/…, nunca iPad/Watch);
   - `simctl boot` + `bootstatus -b`; status bar "9:41" com bateria cheia;
     aparência escura;
   - instalação limpa → `simctl launch <udid> com.zerith.mobile --fresh`
     (o shell anexa `?fresh=1`; o web limpa as credenciais salvas — Keychain e
     localStorage — e abre o onboarding, garantindo o resultado mesmo se o
     Keychain do simulador tiver token antigo) → aguarda 10 s →
     `01-onboarding.png`;
   - `simctl terminate` → `simctl launch <udid> com.zerith.mobile --demo` →
   aguarda 10 s → `02-demo-home.png` (o shell carrega
   `zerithapp://localhost/index.html?demo=1`);
   - opcional (`ZERITH_CAPTURE_DEEPLINK=1`, desligado por padrão):
     `simctl openurl zerith://pair?d=…` com o app aberto → `03-deep-link.png`.
3. Upload **`zerith-ios-screenshots`** (`docs/screenshots/ios/*.png`, 30 dias) e
   resumo no Step Summary. Se o build do simulador ou a captura falharem, as
   etapas usam `continue-on-error: true`: o job termina **verde com
   `::warning::`**, os logs vão para `zerith-ios-simulator-logs`, e o IPA do job
   `build-ipa` **não é afetado**. Se não houver iPhone/simulador, a mensagem
   explica e o job também não falha.

> Os screenshots reais são gerados no runner macOS e ficam nos artefatos. Este
> repositório também pode versionar os PNGs em `docs/screenshots/ios/` após
> uma execução (baixe o artefato e copie); até o primeiro build verde, essa
> pasta pode não existir.

### Como disparar e baixar

```bash
# opção A: push numa branch que casa com os filtros
git push origin feat/ios-app      # ou feat/ios-mobile, ios/…

# opção B: workflow_dispatch (gh CLI)
gh workflow run ios.yml --ref feat/ios-app
gh run list --workflow=ios.yml
gh run watch <run-id>
gh run download <run-id> -n zerith-ios-ipa -D ./artefatos
```

No GitHub: aba **Actions** → workflow → run → artefatos no rodapé; o resumo
(Step Summary) mostra SHA-256 e instruções.

---

## 5. Como assinar e instalar o IPA

O `dist/Zerith-unsigned.ipa` contém `Payload/Zerith.app` compilado para arm64
(dispositivos reais; **não** é simulator build) e **sem assinatura**. O iOS
recusa instalar sem assinatura válida. Opções:

### Sideloadly (Windows ou macOS) — mais simples

1. Baixe o IPA do artefato `zerith-ios-ipa` (ou de `dist/`).
2. Instale o [Sideloadly](https://sideloadly.io/) e o iTunes/Apple Devices no
   Windows (para os drivers).
3. Conecte o iPhone, arraste o IPA, informe seu Apple ID (free ou pago),
   clique em *Start*. O Sideloadly reassina com seu certificado/UDID e instala.
4. No iPhone, se pedido: *Ajustes → Geral → VPN e Gerenciamento de Dispositivos*
   → confie no perfil do desenvolvedor.
5. Com Apple ID **free**, o app expira em ~7 dias e precisa ser reassinado
   (Sideloadly faz isso); com conta **Developer** paga, vale ~1 ano.

### AltStore / SideStore / Feather

- **AltStore** (Mac/Windows + AltServer): instale o AltServer, conecte o iPhone,
  instale o AltStore; depois *My Apps → +* → selecione o IPA. Reassina
  automaticamente no mesmo Wi-Fi com AltServer (ou use SideStore, sem PC).
- **Feather** (iOS, on-device): importe o IPA e assine com um certificado
  `.p12` + `.mobileprovision` (Developer/Ad Hoc/Enterprise) ou conta gratuita;
  instale direto no aparelho.
- **TrollStore** (apenas iOS vulneráveis/jailbreak): instale o IPA sem
  assinatura; não é o caminho para iOS atual atualizado.

### Xcode (Mac) — build assinado direto do código

```bash
open apps/ios/Zerith.xcodeproj
```

Selecione o target **Zerith** → *Signing & Capabilities* → marque *Automatically
manage signing* → escolha seu **Team**; conecte o iPhone e Run (⌘R). O Xcode
cria o provisioning profile com o UDID do aparelho. Para gerar um `.ipa`
assinado: *Product → Archive* → *Distribute App* → *Development/Ad Hoc*.

### `codesign` + `ldid` (manual, macOS)

Para quem já tem certificado (`cert.p12`) e um provisioning profile Ad Hoc/
Development com o UDID do iPhone:

```bash
# 1) descompacta o IPA
unzip -q dist/Zerith-unsigned.ipa -d build/ipa-work
APP=build/ipa-work/Payload/Zerith.app

# 2) importa o certificado no keychain (uma vez)
security create-keychain -p senha build/zerith-signing.keychain-db
security unlock-keychain -p senha build/zerith-signing.keychain-db
security import cert.p12 -k build/zerith-signing.keychain-db -P 'senha-do-p12' -T /usr/bin/codesign

# 3) embute o provisioning profile e extrai os entitlements
cp perfil.mobileprovision "$APP/embedded.mobileprovision"
security cms -D -i perfil.mobileprovision > build/profile.plist
plutil -extract Entitlements xml1 -o build/entitlements.plist build/profile.plist

# 4) reassina (o bundle id do app precisa bater com o do profile; se trocou, veja abaixo)
codesign -f -s "Apple Development: Seu Nome (TEAMID)" \
  --keychain build/zerith-signing.keychain-db \
  --entitlements build/entitlements.plist --generate-entitlement-der "$APP"
codesign -vvv --deep --strict "$APP"

# 5) reempacota
( cd build/ipa-work && zip -qry -X ../Zerith-signed.ipa Payload )
# instale com Xcode (Devices and Simulators → +), ios-deploy ou Apple Configurator
```

`ldid -S` é um *fake-sign* usado em aparelhos com jailbreak/TrollStore; **não**
substitui certificado Apple num iPhone atualizado. Para distribuição Ad Hoc,
o UDID do aparelho precisa estar no profile; para Enterprise, use o certificado
e profile da sua organização (e respeite as políticas dela). Para App Store, é
necessário conta Apple Developer, revisão e metadados — este projeto entrega um
IPA para sideload, **não** um pacote pronto para a App Store.

> Alternativa: configurar um build **assinado no CI** com certificado `.p12`,
> senha e provisioning profile como GitHub Secrets + `xcodebuild -allowProvisioningUpdates`
> / `-exportArchive`. Não incluído de propósito (o pedido é um IPA sem segredos,
> assinado por você).

---

## 6. Como testar

### Deep link `zerith://pair?...`

O gateway/CLI gera o link (`zerith mobile pair` imprime o deep link e o QR). Para
testar sem o PC, use um payload de exemplo (o shell só entrega a URL; o parsing
e a conexão são do app web):

```bash
# app já rodando no simulador/aparelho (com o app instalado)
xcrun simctl openurl booted "zerith://pair?d=eyJ2IjoxLCJ1cmwiOiJodHRwczovL2dhdGV3YXkuemVyaXRoLmV4YW1wbGUiLCJjb2RlIjoiQUJDREVGR0gifQ"
# equivale a {"v":1,"url":"https://gateway.zerith.example","code":"ABCD-EFGH"}

# variante url+code
xcrun simctl openurl booted "zerith://pair?url=https%3A%2F%2Fgateway.zerith.example&code=ABCD-EFGH"
```

- **App aberto**: `.onOpenURL` → `window.__zerithDeepLink(url)` na hora.
- **App fechado (cold start)**: `xcrun simctl openurl booted "zerith://pair?d=..."` com o
  app encerrado inicia o app com a URL; ela fica pendente até o `didFinish` /
  `appReady` e então é entregue (retry de até ~10 s se o handler JS ainda não
  existir).
- O QR lido pelo scanner nativo retorna o texto cru (ex.: `zerith://pair?d=...`)
  ao app web, que chama o mesmo parser.
- O app web trata `zerith://pair?d=` (base64url **sem padding** de
  `{"v":1,"url":...,"code":...}`), `zerith://pair?url=...&code=...` e código
  solto; link inválido/expirado mostra erro no onboarding.

Cold start via `simctl` (o app precisa estar instalado; `openurl` com o app
fechado abre o app e entrega a URL ao `onOpenURL`):

```bash
xcrun simctl terminate booted com.zerith.mobile 2>/dev/null || true
xcrun simctl openurl booted "zerith://pair?d=eyJ2IjoxLCJ1cmwiOiJodHRwczovL2dhdGV3YXkuemVyaXRoLmV4YW1wbGUiLCJjb2RlIjoiQUJDREVGR0gifQ"
```

### Modo demo e screenshots

```bash
xcrun simctl launch booted com.zerith.mobile --demo      # zerithapp://localhost/index.html?demo=1
xcrun simctl launch booted com.zerith.mobile             # normal (onboarding se sem token)
xcrun simctl launch booted com.zerith.mobile --fresh     # ?fresh=1: limpa credenciais salvas (Keychain+localStorage) e abre onboarding — só p/ testes
# equivalente por ambiente:
SIMCTL_CHILD_ZERITH_DEMO=1 xcrun simctl launch booted com.zerith.mobile
```

Captura local (macOS): `bash apps/ios/scripts/capture_screenshots.sh <Zerith.app> docs/screenshots/ios com.zerith.mobile`
(com `ZERITH_CAPTURE_DEEPLINK=1` tenta também o `03-deep-link.png`).

### Bridge / Keychain / câmera / segurança

Roteiro manual completo em [`BRIDGE.md`](BRIDGE.md#10-roteiro-de-teste-manual-simuladoraparelho).
Resumo: no simulador, `getSecret` devolve `null` (sem token → onboarding) e
`setSecret`/`getSecret`/`deleteSecret` persistem no Keychain do simulador; em
aparelho físico, testar scanner negando/permitindo a câmera e pareando com um
gateway real.

Segurança v1.2 (detalhes em [`BRIDGE.md`](BRIDGE.md#7-privacidade-nativa-escudo-de-app-switcher-e-captura-de-tela)):

- **Face ID/Touch ID/senha (`authenticate`)**: no simulador, *Features → Face ID
  → Enrolled*; no app, Ajustes → Segurança → ligar "Bloqueio do app" (o toggle
  só habilita com `biometryAvailable || passcodeAvailable`), mandar o app para
  segundo plano e voltar; o lock screen pede autenticação. *Matching Face* →
  sucesso (`biometryType:"faceId"`); *Non-matching Face* → `denied`; *Cancel* →
  `cancelled` (o lock continua, sem mensagem). Sem Face ID/senha configurada,
  `getDeviceInfo` traz `biometryAvailable:false`/`passcodeAvailable:false` e
  `authenticate` responde `unavailable`. Em aparelho só com senha, o sucesso é
  `biometryType:"passcode"`.
- **Escudo de privacidade**: abra o app switcher (Home duas vezes / gesto) com
  o app aberto → o cartão do Zerith mostra só `#08090C` + Z + "Zerith
  bloqueado"; ao voltar, o escudo some. Inicie gravação de tela/espelhamento
  (Centro de Controle ou QuickTime/AirPlay) → o app fica coberto enquanto a
  captura durar; encerre para voltar ao conteúdo. Com o bloqueio desligado, o
  app volta direto ao conteúdo (o escudo não autentica nem prende).
- **Keychain**: `kSecAttrAccessibleWhenUnlockedThisDeviceOnly`; itens antigos
  migram no primeiro `read`/`write`. Com o aparelho bloqueado o Keychain recusa
  leitura — o app lê credenciais só em foreground.

---

## 7. Como trocar bundle id, ícone e versão

### Bundle id / nome / versão

| O quê | Onde |
| --- | --- |
| Bundle id do app | `apps/ios/project.yml` → `targets.Zerith.settings.base.PRODUCT_BUNDLE_IDENTIFIER` (padrão `com.zerith.mobile`) — o usuário pode trocar por um reverse-DNS seu |
| Bundle id no CI | `.github/workflows/ios.yml` → `env.BUNDLE_ID` (o `package_ipa.sh` compara com o `Info.plist`; se divergir, o build falha com mensagem clara) |
| Nome exibido | `apps/ios/Zerith/Info.plist` → `CFBundleDisplayName` (`Zerith`) |
| Versão / build | `apps/ios/project.yml` → `MARKETING_VERSION` (`1.0.0`) e `CURRENT_PROJECT_VERSION` (`1`) — também no `settings` do target; o workflow/README usam os valores do `Info.plist` processado |
| Scheme do deep link | `Info.plist` → `CFBundleURLTypes` (`zerith`); se trocar, ajuste o app web e o CLI/backend que geram o link |
| Time de assinatura | não é fixado; escolha no Xcode (*Signing & Capabilities*) |

O `Info.plist` referencia `$(PRODUCT_BUNDLE_IDENTIFIER)`, `$(MARKETING_VERSION)`,
`$(CURRENT_PROJECT_VERSION)` e `$(EXECUTABLE_NAME)`; não edite esses valores no
plist, edite em `project.yml`. Para um bundle id só seu (recomendado ao assinar
com conta pessoal, pois `com.zerith.mobile` pode não estar disponível para o seu
time), troque nos dois lugares e rode o workflow.

### Ícone, launch logo e cores

A arte é gerada por `apps/ios/scripts/make_icon.py` (**só Pillow**; desenho
vetorial no script, supersampling + LANCZOS, sem fontes externas). O visual
segue o **Zerith Desktop** (`tokens.css`/`logo-white.svg`/`icons/icon.png`):
dark = obsidiana/preto `#08090C` com tinta branca e acento monocromático, sem
gradientes, glow ou azul decorativo.

- **AppIcon**: fundo `#08090C`; hairline rounded-square discreta (~branco 12%)
  em volta do tile; tile branco `#FFFFFF` arredondado com ~68% do canvas (lado
  700/1024; raio 197 = 9/32 do lado, o mesmo do logo do desktop); Z em tinta obsidiana
  `#08090C` (`--mark-fg`; ~preto) com as proporções do ícone do desktop (Z externo ~54% do tile,
  traço ~10% do tile, miolo quadrado), centrado. Tudo chapado/monocromático.
- **LaunchLogo**: RGB opaco com fundo `#08090C` + o mesmo tile branco/Z escuro (#08090C)
  (tile 164/220 ≈ 75% do canvas). É opaco de propósito: casa exatamente com o
  `LaunchBackground` (#08090C), sem franja de alpha e sem "glow"; no
  `UILaunchScreen` aparece centralizado sobre a mesma cor e no `SplashView` é a
  mesma imagem 220×220 sobre `ZerithPalette.obsidian` — transição contínua.
- `AppIcon.appiconset`: 18 PNGs — iPhone 20@2x/3x, 29@2x/3x, 40@2x/3x,
  60@2x/3x; iPad 20@1x/2x, 29@1x/2x, 40@1x/2x, 76@1x/2x, 83.5@2x; `ios-marketing`
  1024@1x (`AppIcon-1024.png`). **Todos RGB opaco (sem canal alpha)** — a App
  Store rejeita alpha; o script verifica modo/tamanho e falha se algo divergir.
  A arte é full-bleed (o iOS aplica a máscara arredondada).
- `LaunchLogo.imageset`: 1x/2x/3x (220/440/660 px) RGB opaco, fundo #08090C,
  tile branco + Z escuro (#08090C); usado no `UILaunchScreen` e no `SplashView`.
- `LaunchBackground.colorset`: #08090C (precisa casar com `ZerithPalette.obsidian`).
- `AccentColor.colorset`: branco `#FFFFFF` (acento monocromático no dark, como
  `--accent` do desktop).

Para regenerar depois de editar o script:

```bash
# requer apenas Pillow (pip install pillow); neste workspace C:\Python315 tem Pillow 13:
python apps/ios/scripts/make_icon.py      # ou: python3 apps/ios/scripts/make_icon.py
# o script reescreve os PNGs + Contents.json e valida tamanho/alpha/monocromaticidade; commite o resultado
```

Os PNGs são versionados — o CI **não** roda `make_icon.py` (não precisa de
Pillow no runner). Para trocar o ícone por arte própria, mantenha os
mesmos nomes/tamanhos e o formato RGB sem alpha (ou adapte `ICON_ENTRIES` e o
`Contents.json` em `make_icon.py`); para trocar apenas o desenho, edite
`render_app_icon`/`render_launch_logo`. Requisitos da App Store para o ícone:
1024×1024, PNG opaco sem alpha, sem transparência nem cantos arredondados
pré-aplicados (o iOS aplica a máscara). O `validate.py` confere os cabeçalhos
PNG (dimensões, `color_type=2` = RGB sem alpha) e, com Pillow, fundo #08090C,
tile branco, Z escuro (#08090C) e ausência de tint azul.

---

## 8. Validação local (sem macOS/Xcode)

Não há compilador Swift nem Xcode neste ambiente Windows; a compilação real
acontece no job `build-ipa` (GitHub Actions `macos-15`). O que dá para validar
localmente — e está em `scripts/validate.py`:

```bash
python apps/ios/scripts/validate.py
# YAML completo (project.yml + workflow): instale PyYAML
python -m pip install pyyaml        # ou aponte PYTHONPATH para um pyyaml instalado
python apps/ios/scripts/validate.py
```

O que o `validate.py` verifica:

- **`Info.plist`** (via `plistlib`): XML válido, identidade, ATS
  (`NSAllowsArbitraryLoads=false`, `NSAllowsLocalNetworking`, exceção só
  `localhost`), `NSCameraUsageDescription`, `NSFaceIDUsageDescription` (texto
  exato de privacidade do Face ID), `NSLocalNetworkUsageDescription`,
  scheme `zerith`, `UILaunchScreen` (`LaunchBackground`/`LaunchLogo`),
  orientações iPhone/iPad, `UIRequiresFullScreen=false`, status bar clara,
  `UIUserInterfaceStyle=Dark`, `ITSAppUsesNonExemptEncryption=false`, cena
  SwiftUI.
- **Assets**: todos os `Contents.json` são JSON válidos; 18 ícones do AppIcon
  com arquivo existente, dimensões corretas por `idiom`/`size`/`scale`,
  bit depth 8 e `color_type=2` (RGB sem alpha), 1024/ios-marketing presente;
  com Pillow: AppIcon 1024 monocromático (fundo #08090C, tile branco, Z escuro (#08090C),
  sem tint azul); `LaunchLogo` 1x/2x/3x RGB opaco (220/440/660) com fundo
  #08090C, tile branco e Z escuro (#08090C); `LaunchBackground` exatamente #08090C;
  `AccentColor` branco #FFFFFF.
- **`project.yml`** (YAML): nome, deployment target 16.0, bundle id
  `com.zerith.mobile`, `INFOPLIST_FILE`, `AppIcon`, `TARGETED_DEVICE_FAMILY
  "1,2"`, `SWIFT_VERSION 5.0`, source `Zerith/Web` como folder reference
  opcional em resources, scheme `Zerith` (archive Release).
- **Workflow** (YAML): triggers (`workflow_dispatch` + push nas branches/paths
  certos, sem main), `permissions: contents: read`, `concurrency` com
  `cancel-in-progress`, jobs `build-ipa` e `screenshots` em `macos-15`,
  checkout/setup-node/Node 22/cache condicional/`npm ci`|`npm install`/build
  web/sync/XcodeGen (brew + fallback)/`xcodegen generate`/`xcodebuild` Release
  iphoneos sem assinatura/`package_ipa.sh`/artefatos `zerith-ios-ipa` e
  `zerith-ios-screenshots` (30 dias)/Step Summary com SHA-256 e instruções de
  assinatura; `screenshots` com `needs: build-ipa` (o IPA roda primeiro no
  runner; falha do simulador não derruba o IPA), `continue-on-error` e avisos;
  ausência de `${{ secrets.… }}`.
- **Swift** (heurística, não é compilação): presença de 127 marcadores de
  API/contrato nos 7 arquivos (`BundleSchemeHandler`/`WKURLSchemeHandler`/
  `setURLSchemeHandler`/`webView.load(URLRequest:)` e ausência de
  `webView.loadFileURL`, contenção de path traversal, `WeakScriptMessageHandler`
  + `weak delegate`, todas as 12 ações do bridge, `window.__ZERITH_NATIVE__`,
  `__zerithBridgeResolve`, `__zerithDeepLink`, `__zerithNativeLifecycle`,
  `AVCaptureSession`/`sessionQueue`/`startRunning`, Keychain com as constantes
  certas, chrome monocromático sem `sapphire`/azul hardcoded, `alert.view.tintColor
  = UIColor.white`…), ausência de `print(`/`UserDefaults`/`startRunning` no `AppModel`, e
  balanceamento de `{}`/`()`/`[]` ignorando comentários/strings (heurística).
  **Segurança v1.2**: `import LocalAuthentication`, `LAContext`,
  `canEvaluatePolicy`/`evaluatePolicy(.deviceOwnerAuthentication)`, `case
  "authenticate"`, mapeamento de erros (`cancelled`/`denied`/`unavailable`/
  `failed`), `biometryType` (`faceId`/`touchId`/`passcode`/`none`), `reason`
  sanitizada (trim + 180 chars) com fallback, envelope de sucesso
  (`value`/`data`/`biometryType`) e `cancelled:true` só no cancelamento;
  `getDeviceInfo` com `biometryAvailable`/`biometryType`/`passcodeAvailable`;
  `PrivacyShield.swift` com `PrivacyShieldView` opaca
  (`ZerithPalette.obsidian.ignoresSafeArea`), `Text("Zerith bloqueado")`,
  `Image("LaunchLogo")`, `UIWindow(windowScene:)` em nível
  `alert.rawValue + 1` com `UIHostingController`, `isHidden` para mostrar/
  esconder, sem `makeKeyAndVisible`; `AppModel` com
  `privacyShield.setVisible(!isAppActive || isScreenCaptured)`,
  `UIScreen.isCaptured` da cena (sem `UIScreen.main`), handlers de
  `willResignActive`/`didEnterBackground`/`didBecomeActive` e ausência de
  dependência do `appLock`; `AppShellView` observando
  `UIScreen.capturedDidChangeNotification`; `KeychainStore` com
  `kSecAttrAccessibleWhenUnlockedThisDeviceOnly`, sem `AfterFirstUnlock` em
  nenhum Swift, `SecItemAdd`/`SecItemUpdate` com o atributo novo e migração
  best-effort no `read`.
  Opcionalmente, se `tree_sitter` + `tree_sitter_swift` estiverem instalados
  (`pip install tree_sitter tree_sitter_swift`), o `validate.py` também faz o
  parse real da gramática Swift e falha se houver nó de erro de sintaxe — foi
  o que rodou neste ambiente: 7 arquivos, 0 erros de sintaxe. Ainda assim não é
  type-check: isso só o `swiftc`/Xcode no runner macOS faz.
- **Scripts**: `bash -n` nos dois `.sh` (via Git Bash no Windows ou `bash` no
  PATH); `ast.parse` em memória nos `.py` (não cria `__pycache__`); teste funcional do `sync_web.py` (dist falso
  com `/assets/...` → cópia relativa correta, `--check`, dist ausente → erro
  claro); teste funcional do `select_simulator.py` (prefere runtime mais novo e
  iPhone padrão, ignora iPad/Watch/indisponíveis, erro sem iPhone); scripts
  compatíveis com bash 3.2 (sem `mapfile`/`readarray`/arrays associativos).
- **Docs**: README/BRIDGE presentes e cobrindo os tópicos obrigatórios.

O que **só** o CI pode validar: compilação Swift de fato, `xcodegen generate`,
`xcodebuild` (iphoneos e simulador), `actool` (AppIcon/LaunchLogo/cores),
`plutil`/`PlistBuddy`, `lipo`/`file` no binário, empacotamento zip e os
screenshots no simulador. Se o build falhar, o log fica em
`apps/ios/build/logs/xcodebuild-device.log` e no artefato
`zerith-ios-build-logs`; erros de compilação Swift são corrigidos no shell e o
workflow é rodado de novo.

> Ferramentas extras usadas na validação deste ambiente (fora do
> `validate.py`): **actionlint 1.7.12** no `.github/workflows/ios.yml`
> (0 issues), **shellcheck 0.12.0** nos dois scripts bash (0 warnings; os
> blocos `run:` do workflow também passam em `bash -n`), **tree-sitter-swift**
> (0 erros de sintaxe), `npm run typecheck` e `vite build` do app web verdes, e
> um smoke test do bundle já sincronizado em `Zerith/Web` servido por HTTP
> local no Edge headless em viewport 393×852@3x: `?demo=1` → `#/home`, sem
> query → `#/onboarding`, 0 erros de console. O `WKURLSchemeHandler` em si e a
> compilação Swift só são exercitados no runner macOS.

Comandos de apoio:

```bash
# bash -n nos scripts (no Windows, via Git Bash; no macOS/Linux, bash comum)
"C:/Program Files/Git/bin/bash.exe" -n apps/ios/scripts/package_ipa.sh
"C:/Program Files/Git/bin/bash.exe" -n apps/ios/scripts/capture_screenshots.sh

# regenera e valida a arte (requer apenas Pillow)
python apps/ios/scripts/make_icon.py

# validação estática (PyYAML e tree-sitter são opcionais; sem eles roda com avisos)
python -m pip install pyyaml tree_sitter tree_sitter_swift
python apps/ios/scripts/validate.py
```

---

## 9. Limitações e avisos

- **Não é um app publicável na App Store como está**: é um IPA para sideload.
  Publicar exige conta Apple Developer, App Store Connect, revisão, política de
  privacidade, possivelmente `PrivacyInfo.xcprivacy` (privacy manifest) e
  justificativas de uso de APIs; nada disso está incluído. A licença e os
  termos do Zerith continuam valendo.
- **IPA não assinado**: sem certificado/provisioning não instala em iPhone
  real. Apple ID free expira em ~7 dias; Ad Hoc exige UDID no profile;
  Enterprise depende de certificado da organização. O CI não guarda
  certificados nem segredos.
- **Keychain sobrevive à desinstalação** (comportamento do iOS): reinstalar o
  app pode reencontrar o token salvo. Para “zerar” o pareamento, faça logout no
  app (o web chama `deleteSecret` nas chaves) ou apague os itens
  `com.zerith.mobile` no Keychain (simulador: `xcrun simctl keychain <udid> reset`
  zera o Keychain do simulador). O modo demo não grava credenciais.
- **Sem background real**: em segundo plano o iOS suspende o WKWebView; SSE/
  polling param. O shell avisa `background`/`active` para o web pausar/retomar;
  não há background fetch, áudio ou push (APNs) — para isso seria preciso
  `UIBackgroundModes`/entitlements e backend de push.
- **Bloqueio do app (Face ID/Touch ID/senha)**: o toggle, o estado `appLock` e
  o lock screen são do app web; o shell só autentica (`authenticate`) e informa
  o suporte (`getDeviceInfo`). Não há PIN próprio do Zerith — usa-se a
  biometria/senha do aparelho via `LocalAuthentication`. Sem biometria inscrita
  e sem senha do aparelho (`biometryAvailable` e `passcodeAvailable` falsos), o
  toggle fica desabilitado e `authenticate` responde `unavailable`; no
  simulador é preciso *Features → Face ID → Enrolled* (ou definir senha) para
  testar. Como o lock screen é do web, o shell não tem como impedir que o
  conteúdo apareça entre o `didBecomeActive` e a pintura do lock: o web monta o
  lock em `inactive`/`background` (DOM já bloqueado quando o app volta) e o
  escudo nativo cobre até o `didBecomeActive`. Se o bloqueio estiver desligado,
  o app volta direto ao conteúdo (o escudo de privacidade não pede
  autenticação). Não há timeout de reautenticação por inatividade no shell —
  isso é política do web.
- **Escudo de privacidade**: cobre o app switcher/snapshot, alerts, scanner e
  share sheet (janela própria acima de tudo), e cobre o app enquanto
  `UIScreen.isCaptured` (espelhamento AirPlay/QuickTime e gravação de tela pelo
  Centro de Controle). Não é DRM: uma captura física (botões/botão lateral +
  volume) não é sinalizada como `isCaptured` pelo iOS e pode incluir o instante
  exibido; o escudo é a mitigação suportada para app switcher e captura
  declarada. Enquanto a tela estiver sendo espelhada/gravada, o app fica
  coberto mesmo em foreground — encerre a captura para usá-lo. O escudo não
  substitui o lock screen: com o bloqueio desligado ele some ao voltar a ativo
  sem pedir autenticação.
- **Keychain `WhenUnlockedThisDeviceOnly`**: o item só é legível com o aparelho
  desbloqueado e não sai do dispositivo (sem backup/iCloud). O app não roda em
  background; com o aparelho bloqueado, `getSecret` pode falhar com
  `keychain_error` (o web lê credenciais só em foreground). Itens gravados por
  builds anteriores (acessibilidade `AfterFirstUnlock…`) são migrados de forma
  best-effort no primeiro `read` bem-sucedido e em todo `write`; se a
  atualização do atributo for recusada pelo sistema, o item continua legível
  como antes até o próximo `setSecret`/logout+pareamento. Itens antigos que
  nunca forem lidos/regravados permanecem com a acessibilidade antiga até lá.
- **Origem `zerithapp://localhost` + CORS**: o bundle não roda em `file://`
  (ver §1); a origem é o esquema próprio do `WKURLSchemeHandler`. Chamadas ao
  gateway exigem CORS com `Access-Control-Allow-Origin: *` (o gateway do
  projeto responde assim) e preflight para `Authorization`. Se o gateway mudar
  para credenciais/cookies ou CORS restrito por origem, o app nativo para de
  falar com ele. Por ser um esquema custom, APIs que dependem de “secure
  context” podem não existir: o app web já trata isso (clipboard tem fallback
  `execCommand`; share usa o bridge nativo; service worker só registra em
  http/https).
- **HTTP em LAN**: ATS permite HTTPS arbitrário e apenas `localhost`/rede local
  em HTTP; para testes em LAN com IP e HTTP puro pode ser necessário HTTPS ou
  ajuste de ATS (não recomendado em produção). O iOS pode pedir permissão de
  **rede local** ao acessar IPs privados (texto em `NSLocalNetworkUsageDescription`).
- **Câmera**: só no aparelho físico; no simulador o scanner mostra “Câmera
  indisponível” e responde `unavailable`. Negar a permissão → tela nativa com
  “Abrir Ajustes”; o app nunca insiste nem acessa a câmera fora do `scanQR`.
- **Chrome nativo sempre escuro**: `UIUserInterfaceStyle=Dark`. O app web pode
  alternar o tema do conteúdo (`data-theme="light"`), mas launch/splash,
  scanner, alerts e share sheet seguem o modo escuro do iOS.
- **Screenshots**: o CI captura onboarding (launch normal em instalação limpa)
  e home demo (`--demo`). Não há UI test automatizado para navegar até chat,
  ajustes etc.; o `03-deep-link.png` é opcional/experimental (payload fictício,
  comportamento depende do gateway). Se o simulador não estiver disponível no
  runner, o job de screenshots avisa e não derruba o IPA.
- **iPad**: o app roda em iPad (ícones/orientações incluídos, popover do share
  ancorado), mas o foco de design/testes é iPhone; o layout em iPad é o do app
  web responsivo.
- **`localStorage` como espelho**: o app web grava credenciais também em
  `localStorage` como fallback (inclusive no modo nativo). Isso é decisão do
  web (`storage.ts`), fora do shell; o caminho principal é o Keychain. Se quiser
  garantia de “token só no Keychain”, remova o espelho de segredos quando
  `window.__ZERITH_NATIVE__ === true`.
- **Deep link**: scheme custom `zerith://` (sem Universal Links/App Links). Só
  funciona com o app instalado; o parsing é do app web. Não há verificação de
  origem do link (qualquer app/site pode abrir `zerith://pair?...`); o código de
  pareamento é de uso único, TTL 5 min e o gateway limita tentativas — não há
  dados sensíveis na URL além do código temporário.
- **XcodeGen**: o `.xcodeproj` não é versionado; requer `xcodegen` instalado
  (o CI instala). Se o Homebrew falhar, o workflow baixa a release 2.49.1. O
  mínimo exigido é `2.40.0` (`minimumXcodeGenVersion`).
- **`apps/ios/web` é de outro fluxo**: o shell não edita a lógica web. O build
  web precisa gerar `dist/index.html` com assets relativos (`base: './'` no
  `vite.config.ts`; já configurado). O `sync_web.py` valida e ainda normaliza
  caminhos absolutos em HTML/CSS, mas imports absolutos em JS exigiriam corrigir
  o build web. (Com o `BundleSchemeHandler` em `zerithapp://localhost`,
  caminhos absolutos `/assets/...` também funcionariam; o relativo continua
  sendo o esperado para preview/PWA.)
- **Swift não compilado localmente**: o código foi escrito de forma
  conservadora (Swift 5 mode, sem dependências, APIs iOS 16+, main thread,
  `sessionQueue` para câmera, proxy fraco). Ainda assim, a primeira execução do
  workflow é o teste real; erros de compilação são tratados como prioridade.

---

## 10. Troubleshooting

| Sintoma | Causa provável / solução |
| --- | --- |
| `ERRO: build web não encontrado em …/web/dist` | Rode `npm ci && npm run build` em `apps/ios/web` antes; no CI, veja o step “Build web”. |
| `ERRO: dist/index.html não foi gerado` | O build do Vite falhou (TypeScript/erro de build) ou `outDir` mudou. Veja o log do `npm run build`. |
| App abre e mostra “Não foi possível abrir o Zerith” / “pacote web não encontrado” | `Zerith/Web` não foi embutido: rode `sync_web.py` **antes** do `xcodegen generate`; o `Zerith.app` precisa conter `Web/index.html`. No CI, confira o step “Embutir bundle web”. |
| Tela em branco no app nativo (mas preview web ok) | O bundle `Web/` não chegou ao app (tela de erro nativa) ou há erro de JS. Se a tela de erro nativa não aparecer, verifique se o app foi gerado/compilado **depois** do `sync_web.py` e inspecione com o Safari Web Inspector (Mac: *Desenvolvedor → Simulador → Zerith*; requer *Ajustes → Safari → Avançado → Inspetor Web*). O bundle é servido por `zerithapp://localhost` (`BundleSchemeHandler`); NÃO troque por `loadFileURL` — ES modules do Vite não executam em `file://`. |
| `xcodegen: command not found` | `brew install xcodegen` (o workflow já tenta brew → fallback release 2.49.1). |
| `xcodebuild` reclama de assinatura no job do IPA | O build de dispositivo deve passar `CODE_SIGNING_ALLOWED=NO CODE_SIGNING_REQUIRED=NO CODE_SIGN_IDENTITY="" DEVELOPMENT_TEAM=""` (já no workflow). Se você alterou o workflow, confira esses argumentos. |
| `bundle id '…' difere do esperado` no `package_ipa.sh` | Você trocou o bundle id em `project.yml` mas não em `env.BUNDLE_ID` no workflow (ou `EXPECTED_BUNDLE_ID`). Atualize os dois. |
| IPA instala mas o app fecha ao abrir | Assinatura/provisioning inválidos (certificado não confia, UDID fora do profile, bundle id diferente do profile, ou app não reassinado). Reassine com Sideloadly/AltStore/Feather/Xcode. |
| Pareamento falha no app nativo com “erro de rede” | Gateway sem HTTPS válido ou CORS sem `Access-Control-Allow-Origin: *`/preflight; no simulador, `http://localhost` é permitido pelo ATS; IP de LAN em HTTP pode ser bloqueado (use HTTPS). Confira também a permissão de rede local. |
| Keychain não persiste / `keychain_error` | Em aparelho físico, o app precisa estar assinado com entitlements válidos (Sideloadly/AltStore/Xcode geram). No simulador costuma funcionar; se o Keychain do simulador estiver corrompido, `xcrun simctl keychain <udid> reset` (isso apaga os segredos do simulador). |
| `keychain_error` ao voltar do background / com o aparelho bloqueado | Esperado com `kSecAttrAccessibleWhenUnlockedThisDeviceOnly`: o Keychain só é legível com o aparelho desbloqueado. Desbloqueie o aparelho e tente novamente; o app web lê credenciais em foreground. Se persistir com o aparelho desbloqueado, verifique a assinatura (item acima). |
| `authenticate` retorna `unavailable` / o prompt de Face ID não aparece | Não há biometria utilizável nem senha do aparelho (ou a biometria está bloqueada). No simulador: *Features → Face ID → Enrolled* — com Face ID inscrito e sem senha o shell usa o fallback `.deviceOwnerAuthenticationWithBiometrics`; se quiser testar o fluxo de senha, defina uma senha em Ajustes do simulador. Em aparelho físico: configure Face ID/Touch ID e uma senha. Confira que o build tem `NSFaceIDUsageDescription` e `window.__ZERITH_NATIVE_VERSION__` ≥ 1.1.0. No modo demo o web pode simular o bloqueio sem chamar o nativo. |
| Lock screen não sai / `authenticate` retorna `cancelled` | `cancelled` = usuário tocou Cancelar ou o sistema interrompeu (chamada, app foi para background, central de controle). O lock permanece por design; toque em "Desbloquear" de novo. `denied` = Face ID não reconhecido — tente novamente ou use a senha do aparelho. |
| Toggle "Bloqueio do app" desabilitado em Ajustes → Segurança | O web habilita com `biometryAvailable || passcodeAvailable`; ambos falsos = aparelho/simulador sem Face ID/Touch ID inscrito e sem senha. Configure em Ajustes (ou *Features → Face ID → Enrolled* no simulador). Em navegador/PWA sem bridge nativo é esperado ficar desabilitado. |
| Tela "Zerith bloqueado" não some ao voltar ao app | Se houver espelhamento (AirPlay/QuickTime) ou gravação de tela ativos, `UIScreen.isCaptured == true` e o escudo permanece por design — encerre a captura. Sem captura, o escudo some no `didBecomeActive`; se não sumir, verifique se o app está realmente ativo (não suspenso) e o log do simulador. |
| Escudo aparece o tempo todo / pisca ao abrir o app switcher | Esperado: qualquer `willResignActive` (app switcher, central de controle, chamada, alerta do sistema) mostra o escudo opaco antes do snapshot; ele some em `didBecomeActive`. Em tela espelhada/gravada ele fica enquanto a captura durar. |
| Simulador sem câmera / `scanQR` retorna `unavailable` | Esperado no simulador; teste em iPhone físico. |
| `Screenshots` sem PNGs, job verde com aviso | O simulador/build do simulador falhou (runner sem runtime iOS, etc.). Veja `zerith-ios-simulator-logs` e o Step Summary; o IPA não é afetado. Rode novamente ou capture localmente num Mac. |
| `xcodebuild` do simulador falhou por assinatura | O job tenta ad-hoc e, se falhar, repete com `CODE_SIGNING_ALLOWED=NO`; se ambos falharem, veja o log do simulador. |
| Swift não compila após alteração | O log do job `build-ipa` (ou `zerith-ios-build-logs`) aponta arquivo/linha; corrija e rode o workflow de novo. |
| `validate.py` reclama de YAML não validado | Instale PyYAML (`python -m pip install pyyaml`) ou ignore o aviso — o YAML só é validado de fato com PyYAML; no CI o XcodeGen/Actions fazem o parse real. |
| `AppIcon` com aviso de alpha / App Store rejeita ícone | Regenere com `make_icon.py` (RGB sem alpha) e confira `python apps/ios/scripts/validate.py`; o 1024 precisa ser PNG opaco sem transparência. |

---

## 11. Referências

- [`BRIDGE.md`](BRIDGE.md) — contrato JS ⇄ Swift (ações, envelopes, eventos, deep link, demo, segurança).
- [`docs/mobile-protocol.md`](../../docs/mobile-protocol.md) — API do gateway, pareamento, SSE, deep link.
- [`docs/mobile-extensions.md`](../../docs/mobile-extensions.md) — inventário, memória, uso e segurança v1.2 (dispositivos pareados, bloqueio do app, bridge).
- [`apps/ios/web/README.md`](../web/README.md) — app web (UI, demo, bridge do lado JS; se ainda não existir, veja `src/lib/bridge.ts`).
- `crates/zerith-desktop/icons/logo-white.svg` e `crates/zerith-desktop/frontend/src/styles/tokens.css` — marca e tokens usados como referência visual.
- Workflow: [`.github/workflows/ios.yml`](../../.github/workflows/ios.yml).
- Scripts: `apps/ios/scripts/` (`make_icon.py`, `sync_web.py`, `select_simulator.py`, `capture_screenshots.sh`, `package_ipa.sh`, `validate.py`).
