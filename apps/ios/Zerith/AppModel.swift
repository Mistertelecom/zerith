import AVFoundation
import Darwin
import Foundation
import LocalAuthentication
import Security
import SwiftUI
import UIKit
import UserNotifications
import WebKit

/// Pedido de leitura de QR pendente. O `id` é o mesmo `id` da requisição JS
/// (`scanQR`); é usado como identidade do `fullScreenCover` e para responder
/// exatamente à chamada que abriu o scanner.
struct ScanRequest: Identifiable {
    let id: String
}

/// Resultado da leitura nativa de QR (mapeado para o contrato do bridge em
/// `completeScan(requestID:outcome:)`).
enum ScanOutcome: Equatable {
    case success(String)
    case cancelled
    case permissionDenied
    case unavailable
    case failed(String)
}

/// Dono do WKWebView e de toda a ponte nativa.
///
/// Tudo aqui roda na main thread: callbacks do WebKit (`WKScriptMessageHandler`,
/// `WKNavigationDelegate`, `WKUIDelegate`), `.onOpenURL`, notificações do
/// ciclo de vida e callbacks do scanner despachados para a main. As únicas
/// operações fora da main são a configuração/sessão da câmera (numa fila
/// serial própria, ver `QRScannerView.swift`), os completions do
/// `UNUserNotificationCenter` e o completion do `LAContext`, que voltam para a
/// main via `resolve…`/`DispatchQueue.main.async`.
///
/// Retenção: o `WKUserContentController` retém o `WeakScriptMessageHandler`
/// (proxy), que guarda `self` fracamente. `self` retém a `webView`. Não há
/// ciclo de retenção; o modelo vive enquanto o app existir (`@StateObject`).
final class AppModel: NSObject, ObservableObject {
    static let bridgeName = "zerith"
    /// Versão do contrato do bridge/shell. 1.2.0: adiciona Modo de Voz nativo
    /// (`setVoiceOrbVisible`, `voiceStart`, `voiceStop`, `voiceSpeak`,
    /// `voiceCancelSpeech`, `voiceSetState`, `voiceSetApproval` e evento
    /// `window.__zerithVoiceEvent`) — mudanças aditivas/compatíveis.
    static let nativeVersion = "1.2.0"

    @Published var isWebReady = false
    @Published var loadError: String?
    @Published var scanRequest: ScanRequest?
    @Published var terminalRequest: TerminalViewRequest?
    @Published var showVoiceOrb = false
    @Published var isVoiceExpanded = false

    let voiceEngine = VoiceEngine()

    let webView: WKWebView
    /// Handler do esquema `zerithapp://` que serve `Zerith.app/Web/` (ver
    /// `BundleSchemeHandler.swift`). Mantido forte aqui além de registrado na
    /// configuração da WebView.
    private let schemeHandler: BundleSchemeHandler

    /// `true` quando o app foi lançado com `--demo`/`-demo` ou `ZERITH_DEMO=1`.
    private let launchDemo: Bool
    /// `true` quando o app foi lançado com `--fresh` (anexa `?fresh=1` à URL:
    /// o app web ignora credenciais salvas nesta sessão e abre o onboarding).
    /// Usado pelo script de screenshots para tornar o onboarding determinístico
    /// mesmo se o Keychain do simulador ainda tiver um token de execuções
    /// anteriores. O launch normal (sem argumento) não é afetado.
    private let launchFresh: Bool
    private var didStartLoad = false

    // Deep links (`zerith://pair?...`). O shell só entrega a URL crua ao JS.
    private var pendingDeepLinks: [String] = []
    private var lastDeliveredDeepLink: String?
    private var isDeliveringDeepLink = false
    private var deepLinkRetryCount = 0
    private static let maxDeepLinkRetries = 40
    private static let deepLinkRetryDelay: TimeInterval = 0.25

    // Privacidade e autenticação do aparelho.
    /// Janela própria com o escudo opaco (app switcher / tela capturada).
    private let privacyShield = PrivacyShieldController()
    /// `true` entre `didBecomeActive` e `willResignActive`/`didEnterBackground`.
    private var isAppActive = true
    /// `UIScreen.isCaptured`: espelhamento (AirPlay/QuickTime) ou gravação de tela.
    private var isScreenCaptured = false
    /// Evita dois prompts de Face ID/senha simultâneos.
    private var isAuthenticating = false
    private var shortcutObserver: NSObjectProtocol?
    private static let defaultAuthReason = "Desbloqueie o Zerith para continuar."

    // MARK: - Ciclo de vida

    override init() {
        let demo = AppModel.detectDemoMode()
        self.launchDemo = demo
        self.launchFresh = AppModel.detectFreshMode()

        let appVersion = AppModel.bundleString("CFBundleShortVersionString", fallback: "1.0.0")
        let build = AppModel.bundleString("CFBundleVersion", fallback: "1")

        let userContentController = WKUserContentController()
        userContentController.addUserScript(
            WKUserScript(
                source: AppModel.bootstrapScript(appVersion: appVersion, build: build, demo: demo),
                injectionTime: .atDocumentStart,
                forMainFrameOnly: true
            )
        )

        // O bundle web é servido por zerithapp://localhost/... (WKURLSchemeHandler).
        // O bundle do Vite usa ES modules, que o WKWebView não executa a partir de
        // file:// (origem opaca) — ver comentário em BundleSchemeHandler.swift.
        let webRoot = AppModel.localWebRootURL() ?? Bundle.main.bundleURL
        let handler = BundleSchemeHandler(rootDirectory: webRoot)
        self.schemeHandler = handler

        let configuration = WKWebViewConfiguration()
        configuration.websiteDataStore = WKWebsiteDataStore.default()
        configuration.userContentController = userContentController
        configuration.allowsInlineMediaPlayback = true
        configuration.defaultWebpagePreferences.allowsContentJavaScript = true
        configuration.setURLSchemeHandler(handler, forURLScheme: BundleSchemeHandler.scheme)

        // The page runs the voice tasks, and iOS freezes it when the phone
        // locks even while the app itself goes on (background audio). No public
        // API changes that; on a system without this one the page just freezes.
        if configuration.responds(to: NSSelectorFromString("_setAlwaysRunsAtForegroundPriority:")) {
            configuration.setValue(true, forKey: "alwaysRunsAtForegroundPriority")
        }

        let createdWebView = WKWebView(frame: .zero, configuration: configuration)
        self.webView = createdWebView
        super.init()

        // Proxy fraco: o userContentController não segura o AppModel.
        userContentController.add(WeakScriptMessageHandler(delegate: self), name: AppModel.bridgeName)

        wireVoiceCallbacks()
        shortcutObserver = NotificationCenter.default.addObserver(
            forName: .zerithOpenVoiceLive,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            guard let self = self else { return }
            self.showVoiceOrb = true
            self.isVoiceExpanded = true
            self.voiceEngine.startListening()
        }

        createdWebView.navigationDelegate = self
        createdWebView.uiDelegate = self
        createdWebView.allowsBackForwardNavigationGestures = false
        createdWebView.allowsLinkPreview = false
        createdWebView.isOpaque = false
        createdWebView.backgroundColor = ZerithPalette.obsidianUI
        createdWebView.underPageBackgroundColor = ZerithPalette.obsidianUI

        let scrollView = createdWebView.scrollView
        scrollView.backgroundColor = ZerithPalette.obsidianUI
        scrollView.contentInsetAdjustmentBehavior = .never
        scrollView.bounces = true
        scrollView.alwaysBounceVertical = true
        scrollView.bouncesZoom = false
        scrollView.showsVerticalScrollIndicator = false
        scrollView.showsHorizontalScrollIndicator = false
        scrollView.keyboardDismissMode = .interactive
        scrollView.indicatorStyle = .white
        // Acessibilidade: não desligamos o zoom por pinça do UIScrollView
        // (o web decide o próprio comportamento de zoom/texto; ver README).
    }

    // MARK: - Carregamento do bundle web

    /// Carrega `zerithapp://localhost/index.html` (ou `?demo=1` quando em modo
    /// demo), servido pelo `BundleSchemeHandler` a partir de `Zerith.app/Web/`.
    /// Idempotente: chamadas repetidas de `onAppear` não recarregam a página.
    func loadWebApp(force: Bool = false) {
        if didStartLoad && !force { return }
        didStartLoad = true
        loadError = nil
        isWebReady = false

        guard let webRoot = AppModel.localWebRootURL() else {
            loadError = "O pacote web do Zerith não foi encontrado neste build. Reinstale o app ou gere o IPA novamente pelo workflow."
            return
        }
        let indexFile = webRoot.appendingPathComponent("index.html")
        guard FileManager.default.fileExists(atPath: indexFile.path) else {
            loadError = "O pacote web do Zerith não foi encontrado neste build. Reinstale o app ou gere o IPA novamente pelo workflow."
            return
        }

        var components = URLComponents()
        components.scheme = BundleSchemeHandler.scheme
        components.host = BundleSchemeHandler.host
        components.path = "/index.html"
        var queryItems: [URLQueryItem] = []
        if launchDemo {
            queryItems.append(URLQueryItem(name: "demo", value: "1"))
        }
        if launchFresh {
            queryItems.append(URLQueryItem(name: "fresh", value: "1"))
        }
        if !queryItems.isEmpty {
            components.queryItems = queryItems
        }
        guard let targetURL = components.url else {
            loadError = "Não foi possível montar a URL do pacote web embutido."
            return
        }
        webView.load(URLRequest(url: targetURL))
    }

    func reloadWebApp() {
        loadWebApp(force: true)
    }

    /// Procura a pasta `Web/` (folder reference copiada para o app) que contém
    /// `index.html`, com fallbacks tolerantes a variações de nome.
    private static func localWebRootURL() -> URL? {
        let bundle = Bundle.main
        for subdirectory in ["Web", "web", "www", "dist"] {
            if let url = bundle.url(forResource: "index", withExtension: "html", subdirectory: subdirectory) {
                return url.deletingLastPathComponent()
            }
        }
        if let url = bundle.url(forResource: "index", withExtension: "html") {
            return url.deletingLastPathComponent()
        }
        return nil
    }

    // MARK: - Deep link

    /// Chamado por `.onOpenURL`. Guarda a URL e tenta entregar ao JS; se o
    /// WebView ainda não terminou de carregar, a URL fica pendente até o
    /// `didFinish` / `appReady`.
    func handleDeepLink(_ url: URL) {
        let absolute = url.absoluteString
        guard !absolute.isEmpty else { return }
        pendingDeepLinks.append(absolute)
        deliverPendingDeepLinks()
    }

    /// Entrega o primeiro deep link pendente chamando `window.__zerithDeepLink`.
    /// O script devolve `true` quando a função existia; caso contrário tenta de
    /// novo a cada 250 ms (até 40 vezes ≈ 10 s) e também é disparado pelo
    /// `appReady` vindo do JS. Assim não perdemos o link se o bundle web
    /// registrar o handler um pouco depois do `didFinish`.
    private func deliverPendingDeepLinks() {
        guard isWebReady, !isDeliveringDeepLink, !pendingDeepLinks.isEmpty else { return }
        isDeliveringDeepLink = true

        let urlString = pendingDeepLinks[0]
        let literal = AppModel.jsStringLiteral(urlString)
        let script = """
        (function () {
          try {
            window.__ZERITH_INITIAL_DEEPLINK__ = \(literal);
            if (typeof window.__zerithDeepLink === "function") {
              window.__zerithDeepLink(\(literal));
              return true;
            }
          } catch (error) {}
          return false;
        })();
        """

        webView.evaluateJavaScript(script) { [weak self] result, _ in
            let delivered = (result as? Bool) ?? ((result as? NSNumber)?.boolValue ?? false)
            DispatchQueue.main.async {
                guard let self = self else { return }
                self.isDeliveringDeepLink = false

                if delivered {
                    if let index = self.pendingDeepLinks.firstIndex(of: urlString) {
                        self.pendingDeepLinks.remove(at: index)
                    }
                    self.lastDeliveredDeepLink = urlString
                    self.deepLinkRetryCount = 0
                    self.deliverPendingDeepLinks()
                } else if !self.pendingDeepLinks.isEmpty {
                    if self.deepLinkRetryCount < AppModel.maxDeepLinkRetries {
                        self.deepLinkRetryCount += 1
                        DispatchQueue.main.asyncAfter(deadline: .now() + AppModel.deepLinkRetryDelay) { [weak self] in
                            self?.deliverPendingDeepLinks()
                        }
                    }
                }
            }
        }
    }

    // MARK: - Ciclo de vida → JS

    // MARK: - Ciclo de vida, escudo de privacidade e autenticação

    /// `didBecomeActive`: o app voltou a ficar ativo. Reavalia a captura de
    /// tela, remove o escudo de privacidade (salvo se a tela continuar sendo
    /// espelhada/gravada), entrega deep link pendente e avisa o JS. O lock
    /// screen por Face ID/senha (quando o `appLock` está ligado) é do app web.
    func handleAppDidBecomeActive() {
        isAppActive = true
        refreshScreenCaptureState()
        deliverPendingDeepLinks()
        notifyLifecycle("active")
        updatePrivacyShield()
    }

    /// `willResignActive`: o app está prestes a sair de cena (app switcher,
    /// central de controle, chamada, bloqueio…). O escudo opaco entra antes do
    /// snapshot do sistema — o app switcher nunca captura o conteúdo — e o JS
    /// recebe `"inactive"` para montar o lock screen.
    func handleAppWillResignActive() {
        isAppActive = false
        updatePrivacyShield()
        notifyLifecycle("inactive")
    }

    /// `didEnterBackground`: mantém o escudo e avisa o JS (`"background"`).
    func handleAppDidEnterBackground() {
        isAppActive = false
        if !voiceEngine.isLiveModeActive {
            // A result being spoken goes on with the phone locked.
            voiceEngine.stopListening(clearTranscript: false)
        }
        updatePrivacyShield()
        notifyLifecycle("background")
    }

    /// Reavalia `UIScreen.isCaptured` (espelhamento/AirPlay/gravação de tela) e
    /// atualiza o escudo. Chamado no `onAppear`, no `didBecomeActive` e a cada
    /// `UIScreen.capturedDidChangeNotification`.
    func refreshScreenCaptureState() {
        let captured = AppModel.currentScreenIsCaptured()
        if captured != isScreenCaptured {
            isScreenCaptured = captured
        }
        // Garante que a janela do escudo já exista (oculta) antes de qualquer
        // willResignActive: o snapshot do app switcher só alterna isHidden.
        privacyShield.prepare()
        updatePrivacyShield()
    }

    /// O escudo aparece quando o app NÃO está ativo **ou** quando a tela está
    /// sendo capturada. Ao voltar a ativo (e sem captura) ele some — o shell
    /// nunca prende o usuário; o bloqueio por biometria/senha é o lock screen
    /// do app web, somente se o `appLock` estiver ligado.
    private func updatePrivacyShield() {
        privacyShield.setVisible(!isAppActive || isScreenCaptured)
    }

    /// `UIScreen.isCaptured` da cena em primeiro plano (sem a API global
    /// deprecada no iOS 16). `false` se ainda não houver cena.
    private static func currentScreenIsCaptured() -> Bool {
        let scenes = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
        let screen = scenes.first(where: { $0.activationState == .foregroundActive })?.screen ?? scenes.first?.screen
        return screen?.isCaptured ?? false
    }

    /// Chama `window.__zerithNativeLifecycle(state)` se o JS já tiver carregado
    /// e definido a função. `state`: "active" | "inactive" | "background".
    func notifyLifecycle(_ state: String) {
        guard isWebReady else { return }
        let script = "if (typeof window.__zerithNativeLifecycle === \"function\") { try { window.__zerithNativeLifecycle(\(AppModel.jsStringLiteral(state))); } catch (error) {} }"
        if Thread.isMainThread {
            webView.evaluateJavaScript(script, completionHandler: nil)
        } else {
            DispatchQueue.main.async { [weak self] in
                self?.webView.evaluateJavaScript(script, completionHandler: nil)
            }
        }
    }

    // MARK: - Scanner QR (chamado pelo fullScreenCover)

    /// Conclusão da leitura de QR: responde à requisição `scanQR` pendente e
    /// fecha o sheet (o binding `scanRequest` vira `nil`).
    func completeScan(requestID: String, outcome: ScanOutcome) {
        guard let current = scanRequest, current.id == requestID else { return }
        scanRequest = nil

        switch outcome {
        case .success(let raw):
            let code = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            if code.isEmpty {
                resolveError(requestID, code: "scan_failed", message: "O QR Code lido está vazio.")
            } else {
                resolve(requestID, value: code)
            }
        case .cancelled:
            resolveCancelled(requestID, message: "Leitura cancelada.")
        case .permissionDenied:
            resolveError(requestID, code: "permission_denied", message: "Permissão de câmera negada. Ative em Ajustes › Zerith › Câmera.")
        case .unavailable:
            resolveError(requestID, code: "unavailable", message: "Câmera indisponível neste dispositivo. Use o pareamento por URL e código.")
        case .failed(let message):
            resolveError(requestID, code: "scan_failed", message: message.isEmpty ? "Não foi possível ler o QR Code." : message)
        }
    }

    // MARK: - Bridge: JS → Swift

    /// Mensagem recebida em `window.webkit.messageHandlers.zerith.postMessage`.
    /// Formato: `{ id, action, ...params }` (ou `{ id, action, params: {...} }`).
    /// Nunca logamos o corpo: ele pode conter o deviceToken.
    private func handleBridgeMessage(_ body: [String: Any]) {
        let id = AppModel.stringID(body["id"])
        let action = (body["action"] as? String) ?? ""
        let params = (body["params"] as? [String: Any]) ?? body
        guard !id.isEmpty else { return }

        switch action {
        case "getSecret":
            guard let key = AppModel.nonEmptyString(params["key"]), AppModel.isValidSecretKey(key) else {
                resolveError(id, code: "invalid_params", message: "getSecret exige key válida (prefixo zerith.).")
                return
            }
            do {
                if let value = try KeychainStore.read(key: key) {
                    resolve(id, value: value)
                } else {
                    resolve(id, value: NSNull())
                }
            } catch {
                resolveError(id, code: "keychain_error", message: "Não foi possível ler o segredo do Keychain.")
            }

        case "setSecret":
            guard let key = AppModel.nonEmptyString(params["key"]), AppModel.isValidSecretKey(key) else {
                resolveError(id, code: "invalid_params", message: "setSecret exige key válida (prefixo zerith.).")
                return
            }
            guard let value = params["value"] as? String else {
                resolveError(id, code: "invalid_params", message: "setSecret exige value (string).")
                return
            }
            do {
                try KeychainStore.write(key: key, value: value)
                resolve(id, value: true)
            } catch {
                resolveError(id, code: "keychain_error", message: "Não foi possível salvar o segredo no Keychain.")
            }

        case "deleteSecret":
            guard let key = AppModel.nonEmptyString(params["key"]), AppModel.isValidSecretKey(key) else {
                resolveError(id, code: "invalid_params", message: "deleteSecret exige key válida (prefixo zerith.).")
                return
            }
            do {
                try KeychainStore.delete(key: key)
                resolve(id, value: true)
            } catch {
                resolveError(id, code: "keychain_error", message: "Não foi possível apagar o segredo do Keychain.")
            }

        case "haptic":
            // `style` é o nome do contrato; `kind` é aceito por tolerância.
            let style = ((params["style"] as? String) ?? (params["kind"] as? String) ?? "light").lowercased()
            AppModel.performHaptic(style)
            resolve(id, value: true)

        case "scanQR":
            if scanRequest != nil {
                resolveError(id, code: "busy", message: "Já existe uma leitura de QR Code em andamento.")
                return
            }
            scanRequest = ScanRequest(id: id)

        case "share":
            handleShare(id: id, params: params)

        case "openUrl":
            handleOpenUrl(id: id, params: params)

        case "openTerminal":
            let title = (params["title"] as? String) ?? "Terminal"
            let content = (params["content"] as? String) ?? ""
            guard !content.isEmpty else {
                resolveError(id, code: "invalid_params", message: "openTerminal exige content.")
                return
            }
            DispatchQueue.main.async {
                self.terminalRequest = TerminalViewRequest(title: title, content: content)
            }
            resolve(id, value: true)

        case "getDeviceInfo":
            resolve(id, value: AppModel.deviceInfo())

        case "setBadge":
            guard let count = AppModel.intValue(params["count"]) else {
                resolveError(id, code: "invalid_params", message: "setBadge exige count numérico.")
                return
            }
            updateBadge(count: max(0, count), requestID: id)

        case "clearBadge":
            updateBadge(count: 0, requestID: id)

        case "notifyLocal":
            let title = AppModel.nonEmptyString(params["title"]) ?? "Zerith"
            let bodyText = AppModel.nonEmptyString(params["body"]) ?? ""
            guard !bodyText.isEmpty else {
                resolveError(id, code: "invalid_params", message: "notifyLocal exige body não vazio.")
                return
            }
            sendLocalNotification(title: title, body: bodyText, requestID: id)

        case "authenticate":
            // Face ID / Touch ID com fallback para a senha do aparelho
            // (LAContext.evaluatePolicy(.deviceOwnerAuthentication)).
            handleAuthenticate(id: id, params: params)

        case "setVoiceOrbVisible":
            let visible = (params["visible"] as? Bool) ?? ((params["visible"] as? NSNumber)?.boolValue ?? false)
            DispatchQueue.main.async { [weak self] in
                guard let self = self else { return }
                self.showVoiceOrb = visible
                if !visible {
                    self.isVoiceExpanded = false
                    self.voiceEngine.resetAll()
                }
            }
            resolve(id, value: true)

        case "voiceStart":
            let forceFallback = (params["forceFallback"] as? Bool) ?? false
            DispatchQueue.main.async { [weak self] in
                guard let self = self else { return }
                self.isVoiceExpanded = true
                if forceFallback {
                    self.voiceEngine.startListeningFallback()
                } else {
                    self.voiceEngine.startListening()
                }
            }
            resolve(id, value: true)

        case "voiceStop":
            voiceEngine.stopListening(clearTranscript: false)
            resolve(id, value: true)

        case "voiceSpeak":
            guard let text = AppModel.nonEmptyString(params["text"]) else {
                resolveError(id, code: "invalid_params", message: "voiceSpeak exige text não vazio.")
                return
            }
            voiceEngine.enqueueSpeech(text)
            resolve(id, value: true)

        case "voicePlayAudio":
            guard let audioBase64 = AppModel.nonEmptyString(params["audioBase64"]) else {
                resolveError(id, code: "invalid_params", message: "voicePlayAudio exige audioBase64 não vazio.")
                return
            }
            let caption = params["caption"] as? String
            voiceEngine.enqueueAudioBase64(audioBase64, caption: caption)
            resolve(id, value: true)

        case "voiceSetConfig":
            if let useCloudStt = params["useCloudStt"] as? Bool {
                voiceEngine.useCloudStt = useCloudStt
            }
            if let continuousMode = params["continuousMode"] as? Bool {
                voiceEngine.continuousMode = continuousMode
            }
            if let preferGeminiLive = params["preferGeminiLive"] as? Bool {
                voiceEngine.preferGeminiLive = preferGeminiLive
            }
            if let turnMode = params["turnMode"] as? String {
                voiceEngine.turnMode = turnMode
            }
            if let orbStyle = params["orbStyle"] as? String, ["fluid", "constellation", "cubes"].contains(orbStyle) {
                DispatchQueue.main.async { [weak self] in
                    self?.voiceEngine.orbStyle = orbStyle
                }
            }
            if let narrationMode = params["narrationMode"] as? String, ["balanced", "quiet", "detailed"].contains(narrationMode) {
                DispatchQueue.main.async { [weak self] in
                    self?.voiceEngine.narrationMode = narrationMode
                }
            }
            if let terms = params["contextualTerms"] as? [String] {
                voiceEngine.setDynamicContextualTerms(terms)
            }
            resolve(id, value: true)

        case "voiceStartLive":
            guard let wsUrl = AppModel.nonEmptyString(params["wsUrl"]),
                  let model = AppModel.nonEmptyString(params["model"]),
                  let voiceName = AppModel.nonEmptyString(params["voiceName"]) else {
                resolveError(id, code: "invalid_params", message: "voiceStartLive exige wsUrl, model e voiceName.")
                return
            }
            let conversationContext = (params["conversationContext"] as? String) ?? ""
            let rawFeed = (params["initialFeed"] as? [[String: Any]]) ?? []
            let initialFeed: [VoiceFeedEntry] = rawFeed.compactMap { dict in
                guard let text = AppModel.nonEmptyString(dict["text"]) else { return nil }
                let role = (dict["role"] as? String) == "user" ? "user" : "assistant"
                let entryId = AppModel.nonEmptyString(dict["id"]) ?? UUID().uuidString
                return VoiceFeedEntry(id: entryId, role: role, text: text)
            }
            DispatchQueue.main.async { [weak self] in
                guard let self = self else { return }
                self.isVoiceExpanded = true
                self.voiceEngine.startGeminiLive(
                    wsUrl: wsUrl,
                    model: model,
                    voiceName: voiceName,
                    conversationContext: conversationContext,
                    initialFeed: initialFeed
                )
            }
            resolve(id, value: true)

        case "voiceLiveUnavailable":
            voiceEngine.liveUnavailable()
            resolve(id, value: true)

        case "voiceStopLive":
            voiceEngine.stopGeminiLive()
            resolve(id, value: true)

        case "voiceLiveToolResult":
            guard let callId = AppModel.nonEmptyString(params["callId"]) else {
                resolveError(id, code: "invalid_params", message: "voiceLiveToolResult exige callId.")
                return
            }
            let result = (params["result"] as? String) ?? ""
            let toolName = AppModel.nonEmptyString(params["toolName"]) ?? "executar_no_zerith"
            let silentFallback = (params["silent"] as? Bool) ?? ((params["silent"] as? NSNumber)?.boolValue ?? false)
            voiceEngine.sendGeminiToolResponse(callId: callId, result: result, toolName: toolName, silentFallback: silentFallback)
            resolve(id, value: true)

        case "voiceLiveCue":
            if let text = AppModel.nonEmptyString(params["text"]) {
                voiceEngine.sendLiveCue(text)
            }
            resolve(id, value: true)

        case "voiceSetToolActivity":
            let rawTools = (params["tools"] as? [[String: Any]]) ?? []
            let parsed: [VoiceToolActivity] = rawTools.compactMap { dict in
                guard let toolId = AppModel.nonEmptyString(dict["id"]),
                      let name = AppModel.nonEmptyString(dict["name"]) else {
                    return nil
                }
                let summary = (dict["summary"] as? String) ?? ""
                let status = (dict["status"] as? String) ?? "running"
                return VoiceToolActivity(id: toolId, name: name, summary: summary, status: status)
            }
            voiceEngine.setToolActivity(parsed)
            resolve(id, value: true)

        case "voiceCancelSpeech":
            voiceEngine.cancelSpeech()
            resolve(id, value: true)

        case "voiceSetState":
            let rawPhase = AppModel.nonEmptyString(params["phase"]) ?? "idle"
            let phase = VoicePhase(rawValue: rawPhase) ?? .idle
            let status = AppModel.nonEmptyString(params["status"])
            let caption = params["caption"] as? String
            let err = AppModel.nonEmptyString(params["error"])
            voiceEngine.applyRemoteState(phase: phase, status: status, caption: caption, error: err)
            resolve(id, value: true)

        case "voiceSetApproval":
            let clear = (params["clear"] as? Bool) ?? false
            if clear {
                voiceEngine.applyApproval(nil)
            } else if let turnId = AppModel.nonEmptyString(params["turnId"]),
                      let approvalId = AppModel.intValue(params["approvalId"]) {
                let title = AppModel.nonEmptyString(params["title"]) ?? "Aprovação necessária"
                let detail = (params["detail"] as? String) ?? ""
                let allowVoiceConfirm = (params["allowVoiceConfirm"] as? Bool) ?? false
                let critical = (params["critical"] as? Bool) ?? false
                let speech = (params["speech"] as? String) ?? ""
                voiceEngine.applyApproval(VoiceApprovalRequest(turnId: turnId, approvalId: approvalId, title: title, detail: detail, allowVoiceConfirm: allowVoiceConfirm, critical: critical, speech: speech))
            } else {
                voiceEngine.applyApproval(nil)
            }
            resolve(id, value: true)

        case "appReady":
            // O JS registrou `__zerithDeepLink` e está pronto: entrega o que
            // estiver pendente e informa o modo de execução atual.
            let launchURL = pendingDeepLinks.first ?? lastDeliveredDeepLink
            deliverPendingDeepLinks()
            var payload: [String: Any] = ["demo": launchDemo, "native": true]
            if let launchURL = launchURL {
                payload["launchUrl"] = launchURL
            } else {
                payload["launchUrl"] = NSNull()
            }
            resolve(id, value: payload)

        default:
            // Ação desconhecida nunca derruba o app: devolve erro estruturado.
            resolveError(id, code: "unknown_action", message: "Ação nativa desconhecida: \(action.isEmpty ? "(vazia)" : action).")
        }
    }

    // MARK: - Voz (Swift → JS)

    private func wireVoiceCallbacks() {
        voiceEngine.onFinalTranscript = { [weak self] text in
            self?.emitVoiceEvent(["type": "transcript", "text": text, "isFinal": true])
        }
        voiceEngine.onFinalAudio = { [weak self] audioBase64, format, fallbackText in
            self?.emitVoiceEvent([
                "type": "transcriptAudio",
                "audioBase64": audioBase64,
                "format": format,
                "fallbackText": fallbackText,
            ])
        }
        voiceEngine.onInterrupt = { [weak self] in
            self?.emitVoiceEvent(["type": "interrupt"])
        }
        voiceEngine.onSpeechDone = { [weak self] in
            self?.emitVoiceEvent(["type": "speechDone"])
        }
        voiceEngine.onApprovalDecision = { [weak self] turnId, approvalId, decision in
            self?.emitVoiceEvent([
                "type": "approval",
                "turnId": turnId,
                "approvalId": approvalId,
                "decision": decision,
            ])
        }
        voiceEngine.onContinuousModeChanged = { [weak self] enabled in
            self?.emitVoiceEvent(["type": "continuousChanged", "enabled": enabled])
        }
        voiceEngine.onOpenSession = { [weak self] in
            self?.emitVoiceEvent(["type": "openSession"])
        }
        voiceEngine.onLiveStartRequested = { [weak self] in
            self?.emitVoiceEvent(["type": "liveStartRequested"])
        }
        voiceEngine.onLiveToolCall = { [weak self] callId, pedido in
            self?.emitVoiceEvent([
                "type": "liveToolCall",
                "callId": callId,
                "pedido": pedido,
            ])
        }
        voiceEngine.onLiveToolCallCancelled = { [weak self] ids in
            self?.emitVoiceEvent([
                "type": "liveToolCancelled",
                "ids": ids,
            ])
        }
        voiceEngine.onLiveCancelTasks = { [weak self] in
            self?.emitVoiceEvent(["type": "liveCancelTasks"])
        }
        voiceEngine.onLiveTaskStatus = { [weak self] callId in
            self?.emitVoiceEvent(["type": "liveTaskStatus", "callId": callId])
        }
        voiceEngine.onLiveSteerTask = { [weak self] callId, instrucao in
            self?.emitVoiceEvent([
                "type": "liveSteerTask",
                "callId": callId,
                "instrucao": instrucao,
            ])
        }
        voiceEngine.onLiveAnswerQuestion = { [weak self] callId, resposta in
            self?.emitVoiceEvent([
                "type": "liveAnswerQuestion",
                "callId": callId,
                "resposta": resposta,
            ])
        }
        voiceEngine.onLiveGoAway = { [weak self] in
            self?.emitVoiceEvent(["type": "liveGoAway"])
        }
        voiceEngine.onOrbStyleChanged = { [weak self] style in
            self?.emitVoiceEvent(["type": "orbStyleChanged", "style": style])
        }
        voiceEngine.onLiveDisconnected = { [weak self] reason in
            var payload: [String: Any] = ["type": "liveDisconnected"]
            if let reason = reason {
                payload["reason"] = reason
            }
            self?.emitVoiceEvent(payload)
        }
    }

    private func emitVoiceEvent(_ payload: [String: Any]) {
        guard JSONSerialization.isValidJSONObject(payload),
              let data = try? JSONSerialization.data(withJSONObject: payload, options: [.withoutEscapingSlashes]),
              let json = String(data: data, encoding: .utf8) else { return }
        let script = "if (typeof window.__zerithVoiceEvent === \"function\") { window.__zerithVoiceEvent(\(AppModel.jsStringLiteral(json))); }"
        DispatchQueue.main.async { [weak self] in
            self?.webView.evaluateJavaScript(script, completionHandler: nil)
        }
    }

    // MARK: - Ações nativas

    private static func performHaptic(_ style: String) {
        switch style {
        case "success":
            let generator = UINotificationFeedbackGenerator()
            generator.prepare()
            generator.notificationOccurred(.success)
        case "warning":
            let generator = UINotificationFeedbackGenerator()
            generator.prepare()
            generator.notificationOccurred(.warning)
        case "error":
            let generator = UINotificationFeedbackGenerator()
            generator.prepare()
            generator.notificationOccurred(.error)
        case "selection":
            let generator = UISelectionFeedbackGenerator()
            generator.prepare()
            generator.selectionChanged()
        case "medium":
            let generator = UIImpactFeedbackGenerator(style: .medium)
            generator.prepare()
            generator.impactOccurred()
        case "heavy":
            let generator = UIImpactFeedbackGenerator(style: .heavy)
            generator.prepare()
            generator.impactOccurred()
        case "soft":
            let generator = UIImpactFeedbackGenerator(style: .soft)
            generator.prepare()
            generator.impactOccurred()
        case "rigid":
            let generator = UIImpactFeedbackGenerator(style: .rigid)
            generator.prepare()
            generator.impactOccurred()
        default:
            let generator = UIImpactFeedbackGenerator(style: .light)
            generator.prepare()
            generator.impactOccurred()
        }
    }

    private func handleShare(id: String, params: [String: Any]) {
        var items: [Any] = []
        if let title = params["title"] as? String, !title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            items.append(title)
        }
        if let text = params["text"] as? String, !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            items.append(text)
        }
        if let rawURL = params["url"] as? String {
            let trimmed = rawURL.trimmingCharacters(in: .whitespacesAndNewlines)
            if let url = URL(string: trimmed), let scheme = url.scheme?.lowercased(),
               ["http", "https", "mailto", "tel"].contains(scheme) {
                items.append(url)
            }
        }
        guard !items.isEmpty else {
            resolveError(id, code: "invalid_params", message: "share exige ao menos title, text ou url.")
            return
        }
        guard let presenter = topPresenter() else {
            resolveError(id, code: "share_failed", message: "Nenhuma tela disponível para compartilhar.")
            return
        }

        let activity = UIActivityViewController(activityItems: items, applicationActivities: nil)
        if let popover = activity.popoverPresentationController {
            // iPad: ancora no centro da tela para não depender de sourceView de célula.
            popover.sourceView = presenter.view
            popover.sourceRect = CGRect(x: presenter.view.bounds.midX, y: presenter.view.bounds.midY, width: 1, height: 1)
            popover.permittedArrowDirections = []
        }
        presenter.present(activity, animated: true, completion: nil)
        // Resolve ao apresentar; não espera o usuário concluir ou cancelar.
        resolve(id, value: true)
    }

    private func handleOpenUrl(id: String, params: [String: Any]) {
        guard let raw = params["url"] as? String else {
            resolveError(id, code: "invalid_url", message: "openUrl exige url.")
            return
        }
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let url = URL(string: trimmed), let scheme = url.scheme?.lowercased(),
              ["http", "https", "mailto", "tel", "sms"].contains(scheme) else {
            resolveError(id, code: "invalid_url", message: "URL não permitida. Use http, https, mailto, tel ou sms.")
            return
        }
        UIApplication.shared.open(url, options: [:]) { [weak self] success in
            if success {
                self?.resolve(id, value: true)
            } else {
                self?.resolveError(id, code: "open_failed", message: "Não foi possível abrir o link.")
            }
        }
    }

    deinit {
        if let obs = shortcutObserver {
            NotificationCenter.default.removeObserver(obs)
        }
    }

    private func sendLocalNotification(title: String, body: String, requestID: String) {
        let center = UNUserNotificationCenter.current()
        let fire = { [weak self] in
            let content = UNMutableNotificationContent()
            content.title = title
            content.body = body
            content.sound = .default
            let req = UNNotificationRequest(identifier: "zerith-\(UUID().uuidString)", content: content, trigger: nil)
            center.add(req) { error in
                DispatchQueue.main.async {
                    if let error = error {
                        self?.resolveError(requestID, code: "notify_failed", message: error.localizedDescription)
                    } else {
                        self?.resolve(requestID, value: true)
                    }
                }
            }
        }
        center.getNotificationSettings { settings in
            if settings.authorizationStatus == .notDetermined {
                center.requestAuthorization(options: [.alert, .sound]) { granted, _ in
                    if granted { fire() }
                    else {
                        DispatchQueue.main.async { [weak self] in
                            self?.resolve(requestID, value: false)
                        }
                    }
                }
            } else if settings.authorizationStatus == .authorized || settings.authorizationStatus == .provisional {
                fire()
            } else {
                DispatchQueue.main.async { [weak self] in
                    self?.resolve(requestID, value: false)
                }
            }
        }
    }

    /// Badge é best-effort: pede autorização de badge (só na primeira vez) e
    /// usa `UNUserNotificationCenter.setBadgeCount` (iOS 16+).
    private func updateBadge(count: Int, requestID: String) {
        let center = UNUserNotificationCenter.current()
        center.getNotificationSettings { [weak self] settings in
            let applyBadge: () -> Void = {
                center.setBadgeCount(count) { error in
                    guard let self = self else { return }
                    if let error = error {
                        self.resolveError(requestID, code: "badge_failed", message: error.localizedDescription)
                    } else {
                        self.resolve(requestID, value: true)
                    }
                }
            }
            if settings.authorizationStatus == .notDetermined {
                center.requestAuthorization(options: [.badge]) { _, _ in applyBadge() }
            } else {
                applyBadge()
            }
        }
    }

    // MARK: - Autenticação do aparelho (Face ID / Touch ID / senha)

    /// Ação `authenticate` — autentica com `LAContext` e a política
    /// `.deviceOwnerAuthentication` (Face ID/Touch ID com fallback automático
    /// para a senha do aparelho). Roda na main thread; o completion do
    /// LocalAuthentication pode chegar em outra fila, então sempre voltamos
    /// para a main antes de responder ao bridge. Apenas um prompt por vez.
    ///
    /// Resposta (contrato v1.1, aditivo ao envelope padrão):
    /// - sucesso: `{ok:true, biometryType:"faceId"|"touchId"|"passcode",
    ///   value:{ok:true, biometryType}, data:{...}}`;
    /// - falha: `{ok:false, error:{code,message}, code, message,
    ///   biometryType:"faceId"|"touchId"|"none", cancelled:true?}` com
    ///   `code` ∈ `cancelled|unavailable|denied|failed`.
    private func handleAuthenticate(id: String, params: [String: Any]) {
        guard !isAuthenticating else {
            resolveAuthFailure(id: id, code: "failed", message: "Já existe uma autenticação em andamento.", biometryType: "none")
            return
        }

        let requestedReason = ((params["reason"] as? String) ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        let reason = requestedReason.isEmpty ? AppModel.defaultAuthReason : String(requestedReason.prefix(180))
        isAuthenticating = true

        let context = LAContext()
        // A primeira chamada popula `context.biometryType` (faceID/touchID/none).
        var biometryError: NSError?
        let biometryAvailable = context.canEvaluatePolicy(.deviceOwnerAuthenticationWithBiometrics, error: &biometryError)
        // Tipo "utilizável": só reporta faceId/touchId quando a biometria está
        // de fato disponível/inscrita; caso contrário "none". Assim o app web
        // não habilita o bloqueio por biometria quando só há hardware sem
        // inscrição (a senha do aparelho é coberta por `passcodeAvailable`).
        let contextBiometryType = biometryAvailable ? AppModel.biometryTypeString(context.biometryType) : "none"
        var policyError: NSError?
        let canDeviceOwnerAuthentication = context.canEvaluatePolicy(.deviceOwnerAuthentication, error: &policyError)

        guard canDeviceOwnerAuthentication || biometryAvailable else {
            isAuthenticating = false
            let code = AppModel.authErrorCode(policyError)
            let message = AppModel.authErrorMessage(for: code, error: policyError)
            resolveAuthFailure(id: id, code: code, message: message, biometryType: contextBiometryType)
            return
        }

        let completion: (Bool, Error?) -> Void = { [weak self] success, error in
            DispatchQueue.main.async {
                guard let self = self else { return }
                self.isAuthenticating = false
                if success {
                    let usedType = AppModel.authenticatedBiometryType(context.biometryType, biometryAvailable: biometryAvailable)
                    self.resolveAuthSuccess(id: id, biometryType: usedType)
                } else {
                    let code = AppModel.authErrorCode(error)
                    let message = AppModel.authErrorMessage(for: code, error: error)
                    self.resolveAuthFailure(id: id, code: code, message: message, biometryType: contextBiometryType)
                }
            }
        }

        // Política principal: `.deviceOwnerAuthentication` — Face ID/Touch ID
        // com fallback para a senha do aparelho. Exceção restrita: aparelho/
        // simulador com biometria inscrita mas SEM senha configurada, onde
        // `.deviceOwnerAuthentication` fica indisponível (`passcodeNotSet`);
        // aí autenticamos só com a biometria, que é o que existe. Em aparelho
        // real com Face ID/Touch ID inscrito há senha, então a política
        // principal é sempre a usada.
        if canDeviceOwnerAuthentication {
            context.evaluatePolicy(.deviceOwnerAuthentication, localizedReason: reason, reply: completion)
        } else {
            context.evaluatePolicy(.deviceOwnerAuthenticationWithBiometrics, localizedReason: reason, reply: completion)
        }
    }

    /// Tipo de biometria do `LAContext` → string do contrato.
    /// `.none` significa "sem biometria" (pode haver senha do aparelho).
    private static func biometryTypeString(_ type: LABiometryType) -> String {
        switch type {
        case .faceID: return "faceId"
        case .touchID: return "touchId"
        case .none: return "none"
        @unknown default: return "none"
        }
    }

    /// Tipo reportado no SUCESSO: se a biometria não estava utilizável antes da
    /// autenticação (`biometryAvailable == false`) — aparelho só com senha,
    /// biometria não inscrita/bloqueada — o sucesso só pode ter vindo da senha
    /// do aparelho → `"passcode"`. Com biometria disponível, reporta o tipo do
    /// contexto (`faceId`/`touchId`); se o usuário cair no fallback manual de
    /// senha, o iOS não expõe qual método foi usado e mantemos o tipo da
    /// biometria. `"none"` nunca é sucesso.
    private static func authenticatedBiometryType(_ type: LABiometryType, biometryAvailable: Bool) -> String {
        guard biometryAvailable else { return "passcode" }
        switch type {
        case .faceID: return "faceId"
        case .touchID: return "touchId"
        case .none: return "passcode"
        @unknown default: return "passcode"
        }
    }

    /// Mapeia `LAError` para os códigos do contrato:
    /// - `cancelled`: usuário/sistema cancelou (`userCancel`, `systemCancel`,
    ///   `appCancel`, `userFallback`);
    /// - `denied`: autenticação recusada/falhou (`authenticationFailed`);
    /// - `unavailable`: não há como autenticar agora (`biometryNotAvailable`,
    ///   `biometryNotEnrolled`, `biometryLockout`, `passcodeNotSet`,
    ///   `invalidContext`, `notInteractive` e `canEvaluatePolicy == false`);
    /// - `failed`: qualquer outro erro.
    private static func authErrorCode(_ error: Error?) -> String {
        guard let laError = error as? LAError else { return "failed" }
        switch laError.code {
        case .userCancel, .systemCancel, .appCancel, .userFallback:
            return "cancelled"
        case .authenticationFailed:
            return "denied"
        case .biometryNotAvailable, .biometryNotEnrolled, .biometryLockout, .passcodeNotSet, .invalidContext, .notInteractive:
            return "unavailable"
        default:
            return "failed"
        }
    }

    /// Mensagem legível em pt-BR para o erro de autenticação (o app web mostra
    /// a mensagem; nunca inclui dados sensíveis).
    private static func authErrorMessage(for code: String, error: Error?) -> String {
        switch code {
        case "cancelled":
            return "Autenticação cancelada."
        case "denied":
            return "Autenticação não reconhecida. Tente novamente."
        case "unavailable":
            if let laError = error as? LAError {
                switch laError.code {
                case .passcodeNotSet:
                    return "Nenhuma senha do aparelho configurada. Defina uma senha em Ajustes para usar o bloqueio do Zerith."
                case .biometryNotEnrolled:
                    return "Face ID/Touch ID não está configurado neste aparelho. Use a senha do aparelho ou configure a biometria em Ajustes."
                case .biometryLockout:
                    return "Biometria bloqueada após muitas tentativas. Use a senha do aparelho ou tente novamente mais tarde."
                case .biometryNotAvailable:
                    return "Face ID/Touch ID não está disponível neste aparelho. Use a senha do aparelho."
                default:
                    break
                }
            }
            return "Autenticação indisponível neste aparelho. Configure Face ID, Touch ID ou uma senha em Ajustes."
        default:
            return "Não foi possível autenticar. Tente novamente."
        }
    }

    /// Estado da autenticação do aparelho para `getDeviceInfo`:
    /// - `available`: biometria utilizável agora (Face ID/Touch ID inscrito e
    ///   não bloqueado) → `biometryAvailable`;
    /// - `type`: `"faceId"` | `"touchId"` somente quando `available == true`;
   /// - `authenticationAvailable`: existe senha do aparelho (biometria exige
    ///   senha) → `passcodeAvailable`; é o que habilita o bloqueio do app.
    private static func biometryInfo() -> (available: Bool, type: String, authenticationAvailable: Bool) {
        let biometryContext = LAContext()
        var biometryError: NSError?
        let available = biometryContext.canEvaluatePolicy(.deviceOwnerAuthenticationWithBiometrics, error: &biometryError)
        let type = available ? biometryTypeString(biometryContext.biometryType) : "none"

        let authenticationContext = LAContext()
        var authenticationError: NSError?
        let authenticationAvailable = authenticationContext.canEvaluatePolicy(.deviceOwnerAuthentication, error: &authenticationError)
        return (available, type, authenticationAvailable)
    }

    // MARK: - Ambiente / dispositivo

    private static func detectDemoMode() -> Bool {
        let arguments = ProcessInfo.processInfo.arguments
        if arguments.contains("--demo") || arguments.contains("-demo") || arguments.contains("--zerith-demo") {
            return true
        }
        let raw = (ProcessInfo.processInfo.environment["ZERITH_DEMO"] ?? "").lowercased()
        return raw == "1" || raw == "true" || raw == "yes"
    }

    /// `--fresh` (ou `-fresh`): apenas repassa `?fresh=1` ao app web; ver
    /// `launchFresh`. Não altera o modo demo nem o launch normal.
    private static func detectFreshMode() -> Bool {
        let arguments = ProcessInfo.processInfo.arguments
        return arguments.contains("--fresh") || arguments.contains("-fresh")
    }

    private static func bundleString(_ key: String, fallback: String) -> String {
        if let value = Bundle.main.object(forInfoDictionaryKey: key) as? String, !value.isEmpty {
            return value
        }
        return fallback
    }

    /// Injetado em `documentStart` (main frame). O JS usa
    /// `window.__ZERITH_NATIVE__ === true` para escolher Keychain em vez de
    /// localStorage; `__ZERITH_DEMO__` é `true` somente em modo demo.
    private static func bootstrapScript(appVersion: String, build: String, demo: Bool) -> String {
        return """
        (function () {
          window.__ZERITH_NATIVE__ = true;
          window.__zerithNativePlatform = "ios";
          window.__ZERITH_NATIVE_VERSION__ = \(jsStringLiteral(nativeVersion));
          window.__ZERITH_APP_VERSION__ = \(jsStringLiteral(appVersion));
          window.__ZERITH_BUILD__ = \(jsStringLiteral(build));
          window.__ZERITH_DEMO__ = \(demo ? "true" : "false");
        })();
        """
    }

    private static func deviceInfo() -> [String: Any] {
        let bundle = Bundle.main
        let device = UIDevice.current
        let version = bundleString("CFBundleShortVersionString", fallback: "1.0.0")
        let build = bundleString("CFBundleVersion", fallback: "1")
        let bundleID = bundle.bundleIdentifier ?? "com.zerith.mobile"
        let biometry = biometryInfo()
        return [
            "native": true,
            "platform": "ios",
            "model": device.model,
            "machine": machineIdentifier(),
            "name": device.name,
            "systemName": device.systemName,
            "systemVersion": device.systemVersion,
            "appVersion": version,
            "build": build,
            "bundleId": bundleID,
            "locale": Locale.current.identifier,
            // Autenticação do aparelho (contrato v1.1): o app web usa
            // `biometryAvailable || passcodeAvailable` para habilitar o
            // bloqueio do app; `biometryType` é "faceId" | "touchId" | "none".
            "biometryAvailable": biometry.available,
            "biometryType": biometry.type,
            "passcodeAvailable": biometry.authenticationAvailable
        ]
    }

    /// Identificador de hardware (ex.: "iPhone16,1"), via `uname`.
    private static func machineIdentifier() -> String {
        var systemInfo = utsname()
        _ = uname(&systemInfo)
        // `machine` é uma tupla de CChar terminada em NUL; lemos os bytes como UTF-8.
        let identifier: String = withUnsafeBytes(of: &systemInfo.machine) { raw in
            let bytes = raw.prefix { $0 != 0 }
            return String(decoding: bytes, as: UTF8.self)
        }
        return identifier.isEmpty ? "iOS" : identifier
    }

    // MARK: - Apresentação (UIKit a partir do SwiftUI)

    /// View controller mais acima na hierarquia (para share sheet, alerts de JS
    /// e popover do iPad). A janela do escudo de privacidade é sempre excluída:
    /// alerts/share sheet são apresentados na janela do WebView (principal),
    /// nunca na `UIWindow` do escudo.
    private func topPresenter() -> UIViewController? {
        let scenes = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
        let windows = scenes.flatMap { $0.windows }
        let shieldWindow = privacyShield.overlayWindow
        let presenterWindow = windows.first(where: { $0.isKeyWindow && $0 !== shieldWindow })
            ?? webView.window
            ?? windows.first(where: { $0 !== shieldWindow })
            ?? windows.first
        guard var top = presenterWindow?.rootViewController else {
            return nil
        }
        while let presented = top.presentedViewController, !presented.isBeingDismissed {
            top = presented
        }
        return top
    }

    // MARK: - Bridge: Swift → JS

    /// Chama `window.__zerithBridgeResolve(id, resultJson)` com `resultJson`
    /// como STRING JSON (o JS faz `JSON.parse`; ver BRIDGE.md).
    private func resolve(_ id: String, value: Any) {
        resolvePayload(id: id, payload: ["ok": true, "value": value, "data": value])
    }

    private func resolveError(_ id: String, code: String, message: String) {
        resolvePayload(id: id, payload: [
            "ok": false,
            "error": ["code": code, "message": message],
            "code": code,
            "message": message
        ])
    }

    private func resolveCancelled(_ id: String, message: String) {
        resolvePayload(id: id, payload: [
            "ok": false,
            "cancelled": true,
            "error": ["code": "cancelled", "message": message],
            "code": "cancelled",
            "message": message
        ])
    }

    /// Sucesso de `authenticate` (contrato v1.1, aditivo): envelope padrão com
    /// `value`/`data` = `{ok:true, biometryType}` **e** `biometryType` no topo
    /// (leitores que consomem o objeto cru também funcionam).
    private func resolveAuthSuccess(id: String, biometryType: String) {
        let result: [String: Any] = ["ok": true, "biometryType": biometryType]
        resolvePayload(id: id, payload: [
            "ok": true,
            "biometryType": biometryType,
            "value": result,
            "data": result
        ])
    }

    /// Falha de `authenticate`: erro estruturado + `biometryType` do contexto;
    /// `cancelled:true` somente quando o código é `cancelled` (para o
    /// `BridgeError.cancelled` do JS).
    private func resolveAuthFailure(id: String, code: String, message: String, biometryType: String) {
        var payload: [String: Any] = [
            "ok": false,
            "biometryType": biometryType,
            "error": ["code": code, "message": message],
            "code": code,
            "message": message
        ]
        if code == "cancelled" {
            payload["cancelled"] = true
        }
        resolvePayload(id: id, payload: payload)
    }

    private func resolvePayload(id: String, payload: [String: Any]) {
        guard !id.isEmpty else { return }
        guard JSONSerialization.isValidJSONObject(payload),
              let data = try? JSONSerialization.data(withJSONObject: payload, options: [.withoutEscapingSlashes]),
              let json = String(data: data, encoding: .utf8) else { return }

        let script = "if (typeof window.__zerithBridgeResolve === \"function\") { window.__zerithBridgeResolve(\(AppModel.jsStringLiteral(id)), \(AppModel.jsStringLiteral(json))); }"
        DispatchQueue.main.async { [weak self] in
            self?.webView.evaluateJavaScript(script, completionHandler: nil)
        }
    }

    /// Literal de string JavaScript seguro (escape via JSONSerialization).
    /// Usado para `id`, URL de deep link, estado de lifecycle e o JSON inteiro.
    static func jsStringLiteral(_ value: String) -> String {
        guard let data = try? JSONSerialization.data(withJSONObject: [value], options: [.withoutEscapingSlashes]),
              let wrapped = String(data: data, encoding: .utf8),
              wrapped.hasPrefix("["), wrapped.hasSuffix("]") else {
            return "\"\""
        }
        var literal = String(wrapped.dropFirst().dropLast())
        // U+2028/U+2029 são válidos em JSON mas problemáticos em JS antigo.
        literal = literal.replacingOccurrences(of: "\u{2028}", with: "\\u2028")
        literal = literal.replacingOccurrences(of: "\u{2029}", with: "\\u2029")
        return literal
    }

    // MARK: - Parsing tolerante de parâmetros

    private static func stringID(_ raw: Any?) -> String {
        if let text = raw as? String { return text }
        if let number = raw as? NSNumber { return number.stringValue }
        return ""
    }

    private static func nonEmptyString(_ raw: Any?) -> String? {
        guard let text = raw as? String else { return nil }
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? nil : trimmed
    }

    /// Restringe as chaves do Keychain acessíveis pelo bridge ao namespace `zerith.*`.
    private static func isValidSecretKey(_ key: String) -> Bool {
        guard key.hasPrefix("zerith."), key.count <= 128 else { return false }
        return key.unicodeScalars.allSatisfy { scalar in
            let v = scalar.value
            return (v >= 0x30 && v <= 0x39) // 0-9
                || (v >= 0x41 && v <= 0x5A) // A-Z
                || (v >= 0x61 && v <= 0x7A) // a-z
                || v == 0x2E || v == 0x5F || v == 0x2D // . _ -
        }
    }

    private static func intValue(_ raw: Any?) -> Int? {
        if let number = raw as? NSNumber { return number.intValue }
        if let text = raw as? String { return Int(text.trimmingCharacters(in: .whitespacesAndNewlines)) }
        return nil
    }
}

// MARK: - WKScriptMessageHandler (JS → Swift)

extension AppModel: WKScriptMessageHandler {
    func userContentController(_ userContentController: WKUserContentController, didReceive message: WKScriptMessage) {
        guard message.name == AppModel.bridgeName else { return }
        guard message.frameInfo.isMainFrame else { return }
        let origin = message.frameInfo.securityOrigin
        let scheme = origin.protocol.lowercased()
        let host = origin.host.lowercased()
        guard scheme == BundleSchemeHandler.scheme && (host == BundleSchemeHandler.host || host == "app") else {
            return
        }
        if let body = message.body as? [String: Any] {
            handleBridgeMessage(body)
            return
        }
        // Tolerância: alguns bridges serializam o corpo como string JSON.
        if let text = message.body as? String,
           let data = text.data(using: .utf8),
           let object = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any] {
            handleBridgeMessage(object)
        }
    }
}

// MARK: - WKNavigationDelegate

extension AppModel: WKNavigationDelegate {
    func webView(_ webView: WKWebView, didStartProvisionalNavigation navigation: WKNavigation!) {
        if loadError != nil {
            loadError = nil
        }
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        loadError = nil
        isWebReady = true
        deliverPendingDeepLinks()
        notifyLifecycle("active")
    }

    func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: Error) {
        handleLoadFailure(error)
    }

    func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: Error) {
        handleLoadFailure(error)
    }

    /// Processo de conteúdo do WebKit morreu (memória, crash do WebContent):
    /// recarrega o bundle local em vez de deixar a tela em branco.
    func webViewWebContentProcessDidTerminate(_ webView: WKWebView) {
        isWebReady = false
        loadError = nil
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.3) { [weak self] in
            self?.loadWebApp(force: true)
        }
    }

    /// Política de navegação: o app é um bundle local servido em
    /// `zerithapp://localhost`. Qualquer navegação http(s) do conteúdo é link
    /// externo → abre no app padrão (Safari) e cancela dentro do WebView.
    /// `zerith://` é encaminhado ao JS.
    /// `targetFrame == nil` (target="_blank"/window.open) é deixado para
    /// `createWebViewWith`, que abre externamente e retorna nil.
    func webView(_ webView: WKWebView, decidePolicyFor navigationAction: WKNavigationAction, decisionHandler: @escaping (WKNavigationActionPolicy) -> Void) {
        guard let url = navigationAction.request.url else {
            decisionHandler(.allow)
            return
        }
        let scheme = url.scheme?.lowercased() ?? ""

        if scheme == BundleSchemeHandler.scheme || scheme == "file" || scheme == "about" || scheme == "data" || scheme == "blob" {
            decisionHandler(.allow)
            return
        }
        if scheme == "zerith" {
            decisionHandler(.cancel)
            handleDeepLink(url)
            return
        }
        if navigationAction.targetFrame == nil {
            // Novo window/target=_blank: quem abre é createWebViewWith.
            decisionHandler(.allow)
            return
        }
        openExternally(url)
        decisionHandler(.cancel)
    }

    func webView(_ webView: WKWebView, createWebViewWith configuration: WKWebViewConfiguration, for navigationAction: WKNavigationAction, windowFeatures: WKWindowFeatures) -> WKWebView? {
        if let url = navigationAction.request.url {
            openExternally(url)
        }
        return nil
    }

    private func openExternally(_ url: URL) {
        let scheme = url.scheme?.lowercased() ?? ""
        if scheme == "zerith" {
            handleDeepLink(url)
            return
        }
        if scheme == "http" || scheme == "https" || scheme == "mailto" || scheme == "tel" || scheme == "sms" {
            UIApplication.shared.open(url, options: [:], completionHandler: nil)
        }
    }

    private func handleLoadFailure(_ error: Error) {
        let nsError = error as NSError
        // Navegação cancelada (ex.: link externo redirecionado) não é falha.
        if nsError.domain == NSURLErrorDomain && nsError.code == NSURLErrorCancelled { return }
        if nsError.domain == "WebKitErrorDomain" && nsError.code == 102 { return }
        DispatchQueue.main.async { [weak self] in
            guard let self = self else { return }
            if !self.isWebReady {
                self.loadError = "Não foi possível carregar o aplicativo. Verifique se o pacote web foi incluído no build e tente novamente."
            }
        }
    }
}

// MARK: - WKUIDelegate (alerts/confirm/prompt de JS)

extension AppModel: WKUIDelegate {
    func webView(_ webView: WKWebView, runJavaScriptAlertPanelWithMessage message: String, initiatedByFrame frame: WKFrameInfo, completionHandler: @escaping () -> Void) {
        let alert = UIAlertController(title: "Zerith", message: message, preferredStyle: .alert)
        // Acento monocromático (branco) também nos alerts nativos do iOS.
        alert.view.tintColor = UIColor.white
        alert.addAction(UIAlertAction(title: "OK", style: .default) { _ in completionHandler() })
        if let presenter = topPresenter() {
            presenter.present(alert, animated: true, completion: nil)
        } else {
            completionHandler()
        }
    }

    func webView(_ webView: WKWebView, runJavaScriptConfirmPanelWithMessage message: String, initiatedByFrame frame: WKFrameInfo, completionHandler: @escaping (Bool) -> Void) {
        let alert = UIAlertController(title: "Zerith", message: message, preferredStyle: .alert)
        alert.view.tintColor = UIColor.white
        alert.addAction(UIAlertAction(title: "Cancelar", style: .cancel) { _ in completionHandler(false) })
        alert.addAction(UIAlertAction(title: "OK", style: .default) { _ in completionHandler(true) })
        if let presenter = topPresenter() {
            presenter.present(alert, animated: true, completion: nil)
        } else {
            completionHandler(false)
        }
    }

    func webView(_ webView: WKWebView, runJavaScriptTextInputPanelWithPrompt prompt: String, defaultText: String?, initiatedByFrame frame: WKFrameInfo, completionHandler: @escaping (String?) -> Void) {
        let alert = UIAlertController(title: "Zerith", message: prompt, preferredStyle: .alert)
        alert.view.tintColor = UIColor.white
        alert.addTextField { field in
            field.text = defaultText
            field.autocapitalizationType = .none
            field.autocorrectionType = .no
        }
        alert.addAction(UIAlertAction(title: "Cancelar", style: .cancel) { _ in completionHandler(nil) })
        alert.addAction(UIAlertAction(title: "OK", style: .default) { _ in
            completionHandler(alert.textFields?.first?.text)
        })
        if let presenter = topPresenter() {
            presenter.present(alert, animated: true, completion: nil)
        } else {
            completionHandler(nil)
        }
    }
}

/// Proxy que evita o ciclo `WKUserContentController → handler → AppModel`.
/// O `userContentController` retém o proxy; o proxy só tem `weak` do modelo.
private final class WeakScriptMessageHandler: NSObject, WKScriptMessageHandler {
    private weak var delegate: WKScriptMessageHandler?

    init(delegate: WKScriptMessageHandler) {
        self.delegate = delegate
        super.init()
    }

    func userContentController(_ userContentController: WKUserContentController, didReceive message: WKScriptMessage) {
        delegate?.userContentController(userContentController, didReceive: message)
    }
}
