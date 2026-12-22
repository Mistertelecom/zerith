import Foundation

/// Helpers puros (só Foundation) do protocolo Gemini Live, testáveis sem
/// UIKit/AVFoundation pelo script `scripts/live_protocol_tests/main.swift`.
enum GeminiLiveProtocol {
    /// Payload de `toolResponse` para uma chamada NON_BLOCKING.
    ///
    /// O guia do Gemini Live coloca `scheduling` dentro de `response`; a API
    /// reference coloca como campo do FunctionResponse. Mandamos nos dois
    /// lugares (como o Pipecat faz) para qualquer leitura do servidor aceitar.
    /// `will_continue: false` fecha a chamada assíncrona.
    static func functionResponsePayload(
        callId: String,
        name: String,
        result: String,
        scheduling: String = "WHEN_IDLE",
        willContinue: Bool = false
    ) -> [String: Any] {
        [
            "toolResponse": [
                "functionResponses": [
                    [
                        "id": callId,
                        "name": name,
                        "response": [
                            "result": result,
                            "scheduling": scheduling,
                        ],
                        "scheduling": scheduling,
                        "will_continue": willContinue,
                    ],
                ],
            ],
        ]
    }
}

/// Epoch monotônico de conexões WebSocket do Gemini Live. Cada `connect()`
/// incrementa a época; respostas de ferramentas criadas numa conexão antiga
/// não podem ser enviadas à sessão nova depois de reconexão/resumption.
struct LiveConnectionState {
    private(set) var epoch = 0

    @discardableResult
    mutating func connected() -> Int {
        epoch += 1
        return epoch
    }

    func isStale(callEpoch: Int) -> Bool {
        callEpoch != epoch
    }
}

enum VoiceText {
    /// Lowercase words, no accents or punctuation.
    static func words(_ raw: String) -> [String] {
        raw.folding(options: [.diacriticInsensitive, .caseInsensitive], locale: Locale(identifier: "pt_BR"))
            .lowercased()
            .components(separatedBy: CharacterSet.alphanumerics.inverted)
            .filter { !$0.isEmpty }
    }
}

/// What a spoken sentence answers to a pending approval.
enum VoiceConsent {
    private static let denials: Set<String> = [
        "nao", "cancelar", "cancela", "cancele", "negar", "nego", "abortar", "aborta", "parar", "para", "pare", "recusar", "recuso",
    ]
    private static let yes: Set<String> = [
        "sim", "pode", "ok", "aprovar", "aprovo", "aprovado", "confirmo", "confirmar", "autorizo", "autorizado",
    ]

    /// `"approve"`, `"approve_session"`, `"deny"`, or nil when unclear. A
    /// critical action takes only the word "confirmo": a plain "sim" may be
    /// part of another conversation.
    static func decide(_ raw: String, critical: Bool) -> String? {
        let words = VoiceText.words(raw)
        if critical {
            if words.contains(where: denials.contains) { return "deny" }
            return words.contains("confirmo") ? "approve" : nil
        }
        guard let first = words.first, let last = words.last else { return nil }
        if denials.contains(first) || denials.contains(last) { return "deny" }
        if words.contains("sempre"), words.contains(where: yes.contains) { return "approve_session" }
        // "pode ser que a outra..." is not a yes; a short sentence is.
        return words.count <= 5 && words.contains(where: yes.contains) ? "approve" : nil
    }
}

/// The name that wakes the voice mode, as the pt-BR recognizer writes it.
enum VoiceWake {
    private static let heardAs: Set<String> = [
        "zenith", "zenite", "serith", "serite", "jerith", "jerite", "xerith", "xerite",
    ]
    private static let calls: Set<String> = ["ei", "oi", "ola", "ok", "o", "fala"]

    static func matches(_ raw: String) -> Bool {
        let words = VoiceText.words(raw)
        for (i, word) in words.enumerated() {
            if word.hasPrefix("zeri") || heardAs.contains(word) { return true }
            guard word == "ze" else { continue }
            // "Zé rite" is the name in two words; "ei, Zé" is the nickname.
            if i + 1 < words.count, words[i + 1].hasPrefix("ri") { return true }
            if i > 0, calls.contains(words[i - 1]) { return true }
        }
        return false
    }
}
