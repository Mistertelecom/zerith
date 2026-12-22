import Darwin
import Foundation

func expect(_ condition: @autoclosure () -> Bool, _ message: String) {
    if !condition() {
        fputs("FAIL: \(message)\n", stderr)
        exit(1)
    }
}

// 1. Payload do toolResponse: scheduling nos dois lugares + will_continue false.
let payload = GeminiLiveProtocol.functionResponsePayload(
    callId: "call_123",
    name: "executar_no_zerith",
    result: "ONT liberada"
)
guard let toolResponse = payload["toolResponse"] as? [String: Any],
      let responses = toolResponse["functionResponses"] as? [[String: Any]],
      let first = responses.first,
      let body = first["response"] as? [String: Any] else {
    expect(false, "payload sem toolResponse.functionResponses[0].response")
    exit(1)
}
expect(first["id"] as? String == "call_123", "id deve ser preservado")
expect(first["name"] as? String == "executar_no_zerith", "name deve ser preservado")
expect(first["scheduling"] as? String == "WHEN_IDLE", "scheduling deve estar no topo do FunctionResponse")
expect(body["scheduling"] as? String == "WHEN_IDLE", "scheduling também deve estar dentro de response")
expect(body["result"] as? String == "ONT liberada", "result deve estar em response")
expect(first["will_continue"] as? Bool == false, "will_continue deve ser false na resposta final")
expect(JSONSerialization.isValidJSONObject(payload), "payload deve ser JSON válido")

// 2. Epoch de conexão: reconexão invalida callIds da sessão anterior.
var state = LiveConnectionState()
let epoch1 = state.connected()
expect(epoch1 == 1, "primeira conexão = epoch 1")
expect(!state.isStale(callEpoch: epoch1), "chamada da conexão atual não é stale")
let epoch2 = state.connected()
expect(epoch2 == 2, "reconexão incrementa epoch")
expect(state.isStale(callEpoch: epoch1), "callId da conexão antiga vira stale após reconectar")
expect(!state.isStale(callEpoch: epoch2), "callId da conexão nova não é stale")

// 3. Resultado vazio/unicode continua serializável.
let emptyPayload = GeminiLiveProtocol.functionResponsePayload(
    callId: "c2", name: "consultar_status_tarefa", result: "ação concluída ✓"
)
expect(JSONSerialization.isValidJSONObject(emptyPayload), "payload com unicode válido")

print("OK: GeminiLiveProtocol tests (functionResponse scheduling/will_continue + connection epoch)")

// 3. Aprovação por voz: ação crítica só com "confirmo".
for said in ["sim", "pode", "Pode, sim.", "aprovar", "Confirmo!"] {
    expect(VoiceConsent.decide(said, critical: false) == "approve", "\(said) aprova ação comum")
}
expect(VoiceConsent.decide("aprovar sempre", critical: false) == "approve_session", "sempre vale para a sessão")
for said in ["não", "não aprovar", "cancela", "melhor cancelar"] {
    expect(VoiceConsent.decide(said, critical: false) == "deny", "\(said) nega")
}
expect(VoiceConsent.decide("pode ser que a outra esteja com problema", critical: false) == nil, "conversa não aprova")
expect(VoiceConsent.decide("", critical: false) == nil, "silêncio não aprova")
for said in ["sim", "pode", "aprovar sempre", "ok"] {
    expect(VoiceConsent.decide(said, critical: true) == nil, "\(said) não basta para ação crítica")
}
expect(VoiceConsent.decide("Eu confirmo.", critical: true) == "approve", "confirmo aprova ação crítica")
expect(VoiceConsent.decide("não confirmo", critical: true) == "deny", "negação vence")

// 4. Nome que acorda a voz em espera.
for said in ["Zerith", "ei Zerite, como está?", "Zé Rite veja a OLT", "Olá Zé", "Zenite abre o Google"] {
    expect(VoiceWake.matches(said), "\(said) acorda")
}
for said in ["o zero está errado", "a série terminou", "fui na casa do Zé", "bom dia", ""] {
    expect(!VoiceWake.matches(said), "\(said) não acorda")
}
