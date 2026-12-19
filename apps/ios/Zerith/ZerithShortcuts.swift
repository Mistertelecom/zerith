import AppIntents
import Foundation

extension Notification.Name {
    static let zerithOpenVoiceLive = Notification.Name("zerith.openVoiceLive")
}

/// Atalho nativo iOS 16+ (Botão de Ação / Toque Atrás / Siri / Atalhos)
/// que abre o Zerith diretamente no Modo de Voz (Gemini 4 Live) sem entitlements extras.
@available(iOS 16.0, *)
struct OpenZerithVoiceIntent: AppIntent {
    static var title: LocalizedStringResource = "Falar com Zerith"
    static var description = IntentDescription("Abre o Zerith diretamente no Modo de Voz.")
    static var openAppWhenRun: Bool = true

    @MainActor
    func perform() async throws -> some IntentResult {
        NotificationCenter.default.post(name: .zerithOpenVoiceLive, object: nil)
        return .result()
    }
}

@available(iOS 16.0, *)
struct ZerithAppShortcuts: AppShortcutsProvider {
    static var appShortcuts: [AppShortcut] {
        AppShortcut(
            intent: OpenZerithVoiceIntent(),
            phrases: [
                "Falar com \(.applicationName)",
                "Abrir voz no \(.applicationName)",
            ],
            shortTitle: "Falar com Zerith",
            systemImageName: "waveform"
        )
    }
}
