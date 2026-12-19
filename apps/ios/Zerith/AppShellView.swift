import Combine
import SwiftUI
import UIKit
import WebKit

/// Cores do chrome nativo, alinhadas ao design system do **Zerith Desktop**
/// (`tokens.css`, dark): superfícies em obsidiana `#08090C`, tinta branca e
/// acento monocromático — sem azul, gradiente ou glow decorativo. O restante
/// do visual vem do bundle web.
enum ZerithPalette {
    /// Obsidiana: `--bg-base` do design system (#08090C).
    static let obsidian = Color(red: 8.0 / 255.0, green: 9.0 / 255.0, blue: 12.0 / 255.0)
    static let obsidianUI = UIColor(red: 8.0 / 255.0, green: 9.0 / 255.0, blue: 12.0 / 255.0, alpha: 1.0)
    /// `--label-primary` (#F1F3F7): tinta principal / ícones do chrome nativo.
    static let labelPrimary = Color(red: 241.0 / 255.0, green: 243.0 / 255.0, blue: 247.0 / 255.0)
    /// `--label-secondary` (#A4ACB9): texto de apoio.
    static let labelSecondary = Color(red: 164.0 / 255.0, green: 172.0 / 255.0, blue: 185.0 / 255.0)
    /// `--accent` no dark: branco puro (monocromático).
    static let accent = Color.white
}

/// Raiz visual do app: fundo obsidiana → WKWebView em tela cheia → splash nativo
/// enquanto o bundle web carrega → estado de erro com "Tentar novamente".
///
/// O splash não bloqueia o carregamento: é só uma camada por cima que some
/// (fade) no `didFinish` do WKWebView. O launch screen do sistema (`UILaunchScreen`
/// no Info.plist) usa a mesma cor e a mesma imagem `LaunchLogo`, então a
/// transição launch screen → splash é contínua e não há flash branco.
struct AppShellView: View {
    @ObservedObject var model: AppModel

    var body: some View {
        ZStack {
            ZerithPalette.obsidian.ignoresSafeArea()

            WebView(model: model)
                .ignoresSafeArea()

            if model.isWebReady && model.loadError == nil && model.showVoiceOrb {
                VoiceOrbOverlay(model: model, voice: model.voiceEngine)
                    .zIndex(1)
            }

            if model.loadError == nil && !model.isWebReady {
                SplashView()
                    .transition(.opacity)
                    .zIndex(2)
            }

            if let message = model.loadError {
                LoadErrorView(message: message, onRetry: { model.reloadWebApp() })
                    .transition(.opacity)
                    .zIndex(3)
            }

            AppVersionWatermark()
                .zIndex(4)
        }
        .background(ZerithPalette.obsidian.ignoresSafeArea())
        .preferredColorScheme(.dark)
        .tint(ZerithPalette.accent)
        .onAppear {
            model.loadWebApp()
            // Se o app já abrir com a tela espelhada/gravada, o escudo entra já.
            model.refreshScreenCaptureState()
        }
        .onReceive(NotificationCenter.default.publisher(for: UIApplication.didBecomeActiveNotification)) { _ in
            model.handleAppDidBecomeActive()
        }
        .onReceive(NotificationCenter.default.publisher(for: UIApplication.willResignActiveNotification)) { _ in
            // Escudo opaco de privacidade ANTES do snapshot do app switcher.
            model.handleAppWillResignActive()
        }
        .onReceive(NotificationCenter.default.publisher(for: UIApplication.didEnterBackgroundNotification)) { _ in
            model.handleAppDidEnterBackground()
        }
        .onReceive(NotificationCenter.default.publisher(for: UIScreen.capturedDidChangeNotification).receive(on: DispatchQueue.main)) { _ in
            // Espelhamento (AirPlay/QuickTime) ou gravação de tela começou/terminou.
            model.refreshScreenCaptureState()
        }
        .fullScreenCover(item: $model.scanRequest) { request in
            QRScannerView(onFinish: { outcome in
                model.completeScan(requestID: request.id, outcome: outcome)
            })
        }
        .fullScreenCover(item: $model.terminalRequest) { request in
            NativeTerminalView(request: request, onClose: {
                model.terminalRequest = nil
            })
        }
        .animation(.easeOut(duration: 0.3), value: model.isWebReady)
        .animation(.easeOut(duration: 0.2), value: model.loadError)
    }
}

/// WKWebView criada e configurada uma única vez pelo `AppModel` (o shell não
/// recria a WebView em cada atualização do SwiftUI; o estado do app web é
/// preservado em rotações, troca de tema do sistema etc.).
struct WebView: UIViewRepresentable {
    @ObservedObject var model: AppModel

    func makeUIView(context: Context) -> WKWebView {
        return model.webView
    }

    func updateUIView(_ uiView: WKWebView, context: Context) {
        // Nada a sincronizar: o conteúdo e o estado vivem no bundle web.
    }
}

/// Marca d'água sutil e permanente com a versão do app em todas as telas.
private struct AppVersionWatermark: View {
    private var versionText: String {
        let ver = (Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String)?
            .trimmingCharacters(in: .whitespacesAndNewlines)
        return "v\(ver?.isEmpty == false ? ver! : "0.3.0")"
    }

    var body: some View {
        VStack {
            Spacer()
            HStack {
                Spacer()
                Text(versionText)
                    .font(.system(size: 9.5, weight: .medium, design: .monospaced))
                    .foregroundColor(Color.white.opacity(0.32))
                    .shadow(color: Color.black.opacity(0.55), radius: 2, x: 0, y: 1)
                    .padding(.trailing, 14)
                    .padding(.bottom, 2)
            }
        }
        .allowsHitTesting(false)
        .accessibilityHidden(true)
    }
}

/// Splash nativo: mesma cor e mesma imagem do launch screen do sistema.
struct SplashView: View {
    var body: some View {
        ZStack {
            ZerithPalette.obsidian.ignoresSafeArea()
            Image("LaunchLogo")
                .resizable()
                .interpolation(.high)
                .scaledToFit()
                .frame(width: 220, height: 220)
                .accessibilityHidden(true)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(ZerithPalette.obsidian.ignoresSafeArea())
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("Zerith")
    }
}

/// Estado de falha ao carregar o bundle local (só aparece se o pacote web não
/// estiver embutido ou o processo de conteúdo falhar de forma irrecuperável).
struct LoadErrorView: View {
    let message: String
    let onRetry: () -> Void

    var body: some View {
        ZStack {
            ZerithPalette.obsidian.ignoresSafeArea()

            VStack(spacing: 16) {
                ZStack {
                    Circle()
                        .fill(Color.white.opacity(0.06))
                        .frame(width: 84, height: 84)
                    Image(systemName: "exclamationmark.triangle.fill")
                        .font(.system(size: 30, weight: .semibold))
                        .foregroundColor(ZerithPalette.labelPrimary)
                }
                .accessibilityHidden(true)

                Text("Não foi possível abrir o Zerith")
                    .font(.system(size: 20, weight: .semibold, design: .rounded))
                    .foregroundColor(.white)
                    .multilineTextAlignment(.center)

                Text(message)
                    .font(.system(size: 14.5))
                    .foregroundColor(ZerithPalette.labelSecondary)
                    .multilineTextAlignment(.center)
                    .lineSpacing(3)
                    .fixedSize(horizontal: false, vertical: true)

                Button(action: onRetry) {
                    Text("Tentar novamente")
                        .font(.system(size: 15, weight: .semibold))
                        .foregroundColor(.black)
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 14)
                        .background(
                            RoundedRectangle(cornerRadius: 14, style: .continuous)
                                .fill(Color.white)
                        )
                }
                .buttonStyle(.plain)
                .padding(.top, 6)
                .accessibilityHint("Recarrega o pacote web embutido no app")
            }
            .padding(.horizontal, 30)
            .frame(maxWidth: 380)
        }
        .accessibilityElement(children: .contain)
    }
}
