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
