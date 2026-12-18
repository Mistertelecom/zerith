import SwiftUI
import UIKit

/// Escudo de privacidade nativo — a superfície opaca que cobre o conteúdo.
///
/// Uma `UIWindow` própria, com nível acima de tudo (`alert + 1`), cobre o app
/// inteiro — inclusive o `fullScreenCover` do scanner, alerts de JS e o share
/// sheet — com fundo **opaco** `#08090C`, o Z monocromático e o texto discreto
/// "Zerith bloqueado". É exibida quando o app não está ativo (o snapshot do
/// app switcher captura o escudo, nunca o conteúdo) e enquanto a tela está
/// sendo espelhada/gravada (`UIScreen.isCaptured`).
///
/// Não é uma tela de bloqueio de autenticação: some sozinha ao voltar a ativo
/// (se a tela não estiver capturada), independentemente de o bloqueio por Face
/// ID/senha estar ligado no app web. O `appLock` é o lock screen do web, que
/// pede `authenticate` ao bridge.
///
/// A janela do escudo NÃO vira key window (a janela principal continua key):
/// assim teclado, foco e a apresentação de alerts/share sheet continuam
/// apontando para a janela principal quando o escudo está oculto. Enquanto
/// visível, ela fica acima e intercepta os toques.
struct PrivacyShieldView: View {
    var body: some View {
        ZStack {
            ZerithPalette.obsidian.ignoresSafeArea()

            VStack(spacing: 18) {
                Image("LaunchLogo")
                    .resizable()
                    .interpolation(.high)
                    .scaledToFit()
                    .frame(width: 112, height: 112)
                    .accessibilityHidden(true)

                HStack(spacing: 6) {
                    Image(systemName: "lock.fill")
                        .font(.system(size: 11, weight: .semibold))
                    Text("Zerith bloqueado")
                        .font(.system(size: 14, weight: .medium))
                }
                .foregroundColor(ZerithPalette.labelSecondary)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(ZerithPalette.obsidian.ignoresSafeArea())
        .preferredColorScheme(.dark)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("Zerith bloqueado")
    }
}

/// Gerencia a janela do escudo de privacidade. Uso exclusivo na main thread
/// (chamado pelo `AppModel` nos handlers de ciclo de vida e de captura de tela).
final class PrivacyShieldController {
    private var window: UIWindow?
    private(set) var isVisible = false

    /// Janela do escudo (nil enquanto ainda não criada). O `AppModel` a exclui
    /// ao escolher o presenter de alerts/share sheet.
    var overlayWindow: UIWindow? { window }

    /// Mostra ou esconde o escudo. Idempotente.
    func setVisible(_ visible: Bool) {
        if visible {
            show()
        } else {
            hide()
        }
    }

    /// Pré-cria a janela do escudo (oculta). Chamado no `onAppear`/`didBecomeActive`
    /// para que o primeiro `willResignActive` só precise alternar `isHidden`:
    /// o snapshot do app switcher já encontra o escudo montado e não paga o
    /// custo de criar a `UIWindow` + `UIHostingController` no meio da transição.
    func prepare() {
        _ = shieldWindow()
    }

    private func show() {
        guard !isVisible else { return }
        guard let window = shieldWindow() else { return }
        window.isHidden = false
        isVisible = true
    }

    private func hide() {
        guard isVisible else { return }
        window?.isHidden = true
        isVisible = false
    }

    /// Cria a janela do escudo na cena ativa (uma única vez; depois reutiliza).
    private func shieldWindow() -> UIWindow? {
        if let window = window { return window }
        guard let scene = PrivacyShieldController.activeWindowScene() else { return nil }
        let shield = UIWindow(windowScene: scene)
        // Acima de alerts (UIWindow.Level.alert) e de qualquer outra janela do app.
        shield.windowLevel = UIWindow.Level(rawValue: UIWindow.Level.alert.rawValue + 1)
        shield.backgroundColor = ZerithPalette.obsidianUI
        shield.rootViewController = UIHostingController(rootView: PrivacyShieldView())
        shield.isHidden = true
        window = shield
        return shield
    }

    private static func activeWindowScene() -> UIWindowScene? {
        let scenes = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
        return scenes.first(where: { $0.activationState == .foregroundActive })
            ?? scenes.first(where: { $0.activationState == .foregroundInactive })
            ?? scenes.first
    }
}
