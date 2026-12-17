import SwiftUI

/// Ponto de entrada do app nativo Zerith (SwiftUI + WKWebView).
///
/// O app é um shell nativo fino: a interface é o bundle web embutido
/// (`Web/index.html`, gerado a partir de `apps/ios/web/dist`) e o backend do
/// celular é o gateway HTTPS já existente. O que é nativo: Keychain, haptics,
/// câmera/QR, share sheet, abertura de links externos, deep link `zerith://`,
/// splash/launch screen, ícone e ciclo de vida.
@main
struct ZerithApp: App {
    @StateObject private var model = AppModel()

    var body: some Scene {
        WindowGroup {
            AppShellView(model: model)
                .preferredColorScheme(.dark)
                .onOpenURL { url in
                    // O shell não interpreta o deep link: entrega a URL crua ao JS
                    // (window.__zerithDeepLink). Se o WebView ainda não carregou,
                    // o AppModel guarda a URL e entrega no didFinish / appReady.
                    model.handleDeepLink(url)
                }
        }
    }
}
