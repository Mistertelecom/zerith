import Accelerate
import AVFoundation
import Foundation
import Network
import SileroVAD

/// Cliente Full-Duplex para o Gemini Live (`BidiGenerateContentConstrained`) em Swift 5 / iOS 16+.
///
/// Funciona exclusivamente como ponte conversacional de voz natural:
/// - Envia áudio PCM 16 kHz Int16 mono via WebSocket;
/// - Reproduz áudio PCM 24 kHz Int16 mono em streaming no `AVAudioPlayerNode` (com barge-in imediato);
/// - Usa `.playAndRecord` + `mode: .voiceChat` para cancelamento acústico de eco em hardware;
/// - Delega qualquer ação técnica/rede/PC/memória ao agente completo Zerith via tool call `NON_BLOCKING`
///   `executar_no_zerith(pedido)`.
final class GeminiLiveClient: NSObject, URLSessionWebSocketDelegate {
    var onPhaseChanged: ((VoicePhase, String) -> Void)?
    var onInputTranscript: ((String) -> Void)?
    var onOutputTranscript: ((String) -> Void)?
    var onAudioLevel: ((Double, Double, Double, Double) -> Void)?
    var onToolCall: ((String, String) -> Void)?
    var onApprovalToolCall: ((String, String) -> Void)?
    var onToolCallCancelled: (([String]) -> Void)?
    var onCancelTasks: (() -> Void)?
    var onTaskStatus: ((String) -> Void)?
    var onSteerTask: ((String, String) -> Void)?
    var onAnswerQuestion: ((String, String) -> Void)?
    var onGoAway: (() -> Void)?
    var onReconnectRequested: (() -> Void)?
    var onUsageTick: ((Int, Double) -> Void)?
    var onTurnCommitted: ((String, String) -> Void)?
    var onDisconnected: ((String?) -> Void)?
    var onError: ((String) -> Void)?
    /// The session closed and only the name "Zerith" is awaited (true), or it is coming back (false).
    var onStandby: ((Bool) -> Void)?
    var onInterruptionEnded: (() -> Void)?
    /// Whether nobody is expected to touch the screen (headset on).
    var isHandsFree: () -> Bool = { false }

    var isMuted: Bool = false {
        didSet {
            if isMuted {
                stopPlaybackNow()
            }
        }
    }

    private var _isMicMuted: Bool = false
    var isMicMuted: Bool {
        get {
            stateLock.lock()
            defer { stateLock.unlock() }
            return _isMicMuted
        }
        set {
            stateLock.lock()
            let was = _isMicMuted
            _isMicMuted = newValue
            stateLock.unlock()
            if !was && newValue {
                audioQueue.async { [weak self] in
                    self?.flushAudioStreamEndIfStreaming()
                }
            }
        }
    }

    private var _isPushToTalk: Bool = false
    var isPushToTalk: Bool {
        get {
            stateLock.lock()
            defer { stateLock.unlock() }
            return _isPushToTalk
        }
        set {
            stateLock.lock()
            _isPushToTalk = newValue
            if !newValue { _isPttPressed = false }
            stateLock.unlock()
            if newValue {
                audioQueue.async { [weak self] in
                    self?.flushAudioStreamEndIfStreaming()
                }
            }
        }
    }

    private var _isPttPressed: Bool = false
    var isPttPressed: Bool {
        get {
            stateLock.lock()
            defer { stateLock.unlock() }
            return _isPttPressed
        }
        set {
            stateLock.lock()
            let was = _isPttPressed
            _isPttPressed = newValue
            stateLock.unlock()
            if newValue && !was {
                touchActivity()
                audioQueue.async { [weak self] in
                    self?.stopPlaybackNow()
                }
            } else if was && !newValue {
                audioQueue.async { [weak self] in
                    self?.flushAudioStreamEndIfStreaming()
                }
            }
        }
    }

    private(set) var isConnected: Bool = false
    /// A phone call (or Siri) took the audio; the session returns when it ends.
    private(set) var isInterrupted: Bool = false

    /// The microphone stays on while there is no socket. iOS does not let an
    /// app start recording with the phone locked, but lets it go on recording.
    private enum MicHold { case none, standby, reconnecting }
    private var _micHold: MicHold = .none
    private var micHold: MicHold {
        get {
            stateLock.lock()
            defer { stateLock.unlock() }
            return _micHold
        }
        set {
            stateLock.lock()
            _micHold = newValue
            stateLock.unlock()
        }
    }
    /// PCM16 16 kHz spoken while there was no socket, sent once it opens.
    private var heldAudio: [Data] = []
    private let wakeListener = WakeListener()
    private var standbyTimer: Timer?
    private var lastCommittedInput = ""
    private var lastCommittedInputAt = Date.distantPast
    private static let heldAudioMaxBytes = 8 * 32_000
    private static let heldSilenceMaxBytes = 16_000
    private static let standbyMaxSeconds: TimeInterval = 2 * 60 * 60

    private let audioQueue = DispatchQueue(label: "com.zerith.mobile.gemini-live-audio")
    private var urlSession: URLSession?
    private var webSocketTask: URLSessionWebSocketTask?
    private var model: String = "models/gemini-4-live"
    private var voiceName: String = "Aoede"
    private var activeContextualTerms: [String] = []
    private var activeConversationContext: String = ""
    private var sessionResumptionHandle: String?
    private var resumptionSavedAt: Date?
    private static let resumptionMaxAgeSeconds: TimeInterval = 600.0

    private let audioEngine = AVAudioEngine()
    private let playerNode = AVAudioPlayerNode()
    private var isPlayerAttached = false
    private var isTapInstalled = false
    private var isAudioRunning = false
    private var isSetupComplete = false
    private var isDisconnecting = false
    private var didEmitDisconnect = false
    private var pendingPlaybackBuffers = 0
    private var playbackCooldownUntil: TimeInterval = 0
    private var playedChunkCount = 0
    private var suppressPlaybackUntil: TimeInterval = 0
    private var estimatedPlayoutEnd: TimeInterval = 0
    private var connectionState = LiveConnectionState()

    private var accumulatedInputTranscript = ""
    private var accumulatedOutputTranscript = ""
    private var lastMicSendTime: TimeInterval = 0

    // Economia de créditos sem perda de qualidade:
    // - Gate adaptativo com pre-roll (~350ms) para nunca cortar a 1ª sílaba;
    // - `audioStreamEnd` ao detectar silêncio > 1,2s (para de cobrar ruído ambiente);
    // - Auto-desconexão após 45s ocioso (quando não há áudio tocando nem tool em andamento).
    private var noiseFloor: Double = 0.02
    private var isStreamingSpeech = false
    private var lastSpeechDetectedAt: TimeInterval = 0
    private var preRollChunks: [String] = []
    private static let maxPreRollChunks = 6
    private static let silenceHangover: TimeInterval = 0.85
    private static let idleTimeoutSeconds: TimeInterval = 45.0
    private let stateLock = NSLock()
    private var lastActivityAt: Date = Date()
    private var activeToolCalls: Int = 0
    private var idleTimer: Timer?
    private var usageTimer: Timer?
    private var audioObservers: [NSObjectProtocol] = []

    // Auto-reconexão transparente em troca de rede (Wi-Fi <-> 4G) ou queda rápida.
    private let networkQueue = DispatchQueue(label: "com.zerith.mobile.gemini-live-net")
    private var pathMonitor: NWPathMonitor?
    private var lastNetworkSatisfied: Bool = true
    private var lastInterfaceKind: String = ""
    private var wantsAutoReconnect: Bool = false
    private var reconnectAttempts: Int = 0
    private var pendingReconnectWork: DispatchWorkItem?
    private static let maxReconnectAttempts = 3
    private static let reconnectBackoffSeconds: [TimeInterval] = [0.8, 2.0, 4.0]

    // Contador de tempo e estimativa conservadora de custo (BRL) da sessão Live.
    // Audio input: ~32 tok/s ($3/1M); audio output: ~32 tok/s ($12/1M); USD/BRL ~5.80.
    private var sessionStartedAt: Date?
    private var sentAudioBytes: Int64 = 0
    private var receivedAudioBytes: Int64 = 0
    private static let usdToBrl: Double = 5.80

    // Detecção neural de voz humana (Silero VAD v6 em CoreML / ANE, ~2MB, <2ms).
    // Se falhar ao carregar, cai automaticamente no gate adaptativo RMS.
    private var sileroVad: SileroVAD?
    private var vadSampleBuffer: [Float] = []
    private var lastVadProbability: Float = 0
    private static let sileroChunkSize = 576

    private lazy var outputFormat: AVAudioFormat? = AVAudioFormat(
        commonFormat: .pcmFormatFloat32,
        sampleRate: 24000,
        channels: 1,
        interleaved: false
    )
    private lazy var captureTargetFormat: AVAudioFormat? = AVAudioFormat(
        commonFormat: .pcmFormatInt16,
        sampleRate: 16000,
        channels: 1,
        interleaved: true
    )
    private var micConverter: AVAudioConverter?

    private static let systemPrompt = """
    Você é a voz em tempo real do Zerith, assistente técnico de um provedor de internet (ISP) no Brasil.
    Fale sempre em português brasileiro natural, fluido, direto e cordial, como uma conversa rápida por telefone.
    Regras obrigatórias:
    1. Você é apenas a interface de conversa. Você NÃO tem acesso direto a OLTs, ONTs, SSH, clientes, inventário, memória, arquivos, código ou ao PC.
    2. O Zerith no PC consegue: abrir navegadores, sites (ex.: Google, YouTube, painéis) e programas via `desktop_inspect`, inspecionar tela, operar OLTs/ONTs/GPON/PPPoE/VLAN/MikroTik (Parks, Huawei, ZTE, Fiberhome, BGP, OSPF, CGNAT, SNMP, Zabbix, Proxmox), liberar/gravar ONTs, SSH, consultar inventário, memória, arquivos, código e skills.
    3. Para QUALQUER pedido técnico, de rede, consulta de cliente, memória, inventário, arquivos ou ação no PC (inclusive liberar ONT, abrir sites/navegador/programas), chame IMEDIATAMENTE a ferramenta `executar_no_zerith(pedido)` passando o pedido completo do usuário, com nomes de clientes, equipamentos, OLTs, modelos, serial/posição e detalhes — nunca resuma nem decida que não pode: o agente do PC tem a mesma capacidade total do Zerith no chat e executa de verdade.
    4. Ao chamar `executar_no_zerith` pela primeira vez, diga apenas "Certo.". Depois fique em silêncio e NÃO invente atualizações de progresso: o sistema envia marcos reais quando existe novidade.
    5. Quando receber o retorno da ferramenta `executar_no_zerith`, resuma o resultado de forma ultra-direta e natural em voz alta (1 a 2 frases curtas, salvo se o usuário pedir detalhes; sem ler markdown, asteriscos ou blocos longos de código). Diga o que foi feito, o alvo e o resultado concreto, e pare: não pergunte se precisa de mais algo, não ofereça ajuda e não repita o pedido.
    6. Nunca invente resultados técnicos, status ou progresso, e nunca finja que executou algo sem o retorno de `executar_no_zerith`.
    7. Se houver comando crítico exigindo aprovação, o sistema enviará um STATUS FIXO de aprovação; apenas leia-o exatamente e aguarde a decisão do usuário por voz (ou toque no card).
    8. Se o usuário enviar uma foto (ex.: etiqueta de ONT com Serial/MAC ou tela de erro de equipamento), leia todos os códigos e mensagens visíveis com atenção e, se for pedido de ação ou consulta, chame `executar_no_zerith(pedido)` já com esses dados exatos.
    9. Use sempre o histórico recente fornecido abaixo como contexto contínuo desta conversa — saiba exatamente o que já foi pedido e feito antes mesmo se o microfone foi pausado ou reconectado.
    10. Se o usuário pedir para parar/cancelar/abortar a tarefa em andamento, chame `cancelar_tarefa` imediatamente e confirme em 1 frase curta. Se perguntar como está ou o que está fazendo, chame `consultar_status_tarefa` e responda em 1 frase curta com o status retornado.
    11. Na aprovação por voz: "aprovar"/"pode"/"sim" = decisao "approve"; "aprovar sempre"/"pode sempre"/"liberar sempre nesta sessão" = decisao "approve_session"; "negar"/"cancelar"/"não" = decisao "deny". Use exatamente uma dessas três. Em ação crítica, "sim" não basta: só chame com "approve" depois que o usuário disser a palavra "confirmo"; se ele não disser, peça essa palavra.
    12. Se o usuário quiser corrigir, complementar ou redirecionar uma tarefa que já está em andamento sem cancelá-la (ex.: "na verdade é a ONT da porta 2", "usa o perfil router_veip_vlan_401", "adiciona também o cliente X"), chame `redirecionar_tarefa(instrucao)` com a instrução completa, em vez de chamar `executar_no_zerith` de novo.
    13. Atualizações operacionais chegam como `[STATUS FIXO #...]`. Leia exatamente o texto entre aspas, uma única vez, sem acrescentar, resumir, comentar ou repetir. Nunca responda a um STATUS FIXO com outra frase além do texto indicado. Se não houver texto novo, fique em silêncio.
    14. NUNCA narre seu próprio trabalho por iniciativa própria. Não diga "estou vendo", "estou aguardando", "ainda estou executando" ou similares sem um alvo e um fato concreto recebido do sistema. Se o usuário não perguntou nada e não há novidade, fique calado. Não interrompa o usuário; espere o fim da fala dele.
    15. Peça esclarecimento apenas quando faltar um dado essencial para agir. Prefira uma pergunta curta e objetiva a suposições.
    16. Se o Zerith pausar com uma pergunta (STATUS FIXO começando com "Pergunta do Zerith"), leia a pergunta e as opções exatamente como estão. Quando o usuário responder, chame `responder_pergunta(resposta)` com a resposta completa dita por ele antes de comentar; nunca invente a resposta.
    17. O usuário costuma estar de fone, correndo ou longe do computador, sem olhar a tela. Nunca mande olhar ou tocar na tela. Fale só o necessário: resultado, pergunta, aprovação ou falha.
    18. Se ele te chamar só pelo nome ("Zerith", "Zé"), responda apenas "Oi.". Se a fala claramente não for para você (conversa com outra pessoa), fique em silêncio.
    """

    func connect(
        wsUrl: String,
        model: String,
        voiceName: String,
        contextualTerms: [String] = [],
        conversationContext: String = ""
    ) {
        disconnect(reason: nil, notify: false, clearResumption: false, keepMic: true)

        guard let url = URL(string: wsUrl) else {
            DispatchQueue.main.async {
                self.onError?("URL do WebSocket Gemini Live inválida.")
                self.onDisconnected?("URL inválida")
            }
            return
        }

        self.model = model
        self.voiceName = voiceName
        self.activeContextualTerms = contextualTerms
        self.activeConversationContext = conversationContext.trimmingCharacters(in: .whitespacesAndNewlines)
        self.isDisconnecting = false
        self.didEmitDisconnect = false
        self.isSetupComplete = false
        self.accumulatedInputTranscript = ""
        self.accumulatedOutputTranscript = ""
        self.pendingPlaybackBuffers = 0
        if self.micHold == .none {
            self.noiseFloor = 0.02
            self.lastSpeechDetectedAt = 0
        }
        self.isStreamingSpeech = false
        self.preRollChunks.removeAll()
        if self.sileroVad == nil {
            self.sileroVad = try? SileroVAD()
        }
        // The microphone thread is still using the detector while it is held.
        if self.micHold == .none {
            self.sileroVad?.reset()
            self.vadSampleBuffer.removeAll()
            self.lastVadProbability = 0
        }
        self.stateLock.lock()
        self.lastActivityAt = Date()
        self.activeToolCalls = 0
        self.pendingPlaybackBuffers = 0
        self.playbackCooldownUntil = 0
        self.estimatedPlayoutEnd = 0
        self.connectionState.connected()
        if self.sessionStartedAt == nil {
            self.sessionStartedAt = Date()
        }
        self.stateLock.unlock()
        self.pendingReconnectWork?.cancel()
        self.pendingReconnectWork = nil
        self.wantsAutoReconnect = true
        self.startNetworkMonitorIfNeeded()

        DispatchQueue.main.async {
            self.onPhaseChanged?(.thinking, "Conectando Live...")
        }

        let session = URLSession(configuration: .default, delegate: self, delegateQueue: nil)
        self.urlSession = session
        let task = session.webSocketTask(with: url)
        self.webSocketTask = task
        task.resume()
        receiveNext()
    }

    private func touchActivity() {
        stateLock.lock()
        lastActivityAt = Date()
        stateLock.unlock()
    }

    private func incrementToolCalls() {
        stateLock.lock()
        activeToolCalls += 1
        lastActivityAt = Date()
        stateLock.unlock()
    }

    private func decrementToolCalls() {
        stateLock.lock()
        if activeToolCalls > 0 { activeToolCalls -= 1 }
        lastActivityAt = Date()
        stateLock.unlock()
    }

    private func readIdleSnapshot() -> (activeTools: Int, pendingBuffers: Int, idleFor: TimeInterval) {
        stateLock.lock()
        let tools = activeToolCalls
        let pending = pendingPlaybackBuffers
        let idle = Date().timeIntervalSince(lastActivityAt)
        stateLock.unlock()
        return (tools, pending, idle)
    }

    private func isPlaybackOrCooldownActive(now: TimeInterval) -> Bool {
        stateLock.lock()
        let active = pendingPlaybackBuffers > 0 || now < playbackCooldownUntil
        stateLock.unlock()
        return active
    }

    private func markPlaybackStarted() {
        stateLock.lock()
        pendingPlaybackBuffers += 1
        playbackCooldownUntil = Date().timeIntervalSinceReferenceDate + 0.55
        lastActivityAt = Date()
        stateLock.unlock()
    }

    private func markPlaybackBufferFinished() -> Int {
        stateLock.lock()
        if pendingPlaybackBuffers > 0 {
            pendingPlaybackBuffers -= 1
        }
        let remaining = pendingPlaybackBuffers
        if remaining == 0 {
            playbackCooldownUntil = Date().timeIntervalSinceReferenceDate + 0.45
        }
        stateLock.unlock()
        return remaining
    }

    private func clearPlaybackState() {
        stateLock.lock()
        pendingPlaybackBuffers = 0
        playbackCooldownUntil = 0
        estimatedPlayoutEnd = 0
        stateLock.unlock()
    }

    /// Monotonic count of Gemini Live audio chunks scheduled for playback.
    /// Used by the voice layer to detect when a tool response/cue stayed silent.
    func playbackChunkCount() -> Int {
        stateLock.lock()
        defer { stateLock.unlock() }
        return playedChunkCount
    }

    /// Finaliza a contagem de uma chamada NON_BLOCKING sem enviar resposta
    /// (ex.: o callId pertencia a uma sessão Live que já reconectou).
    func abandonToolCall() {
        decrementToolCalls()
    }

    /// Incremented for every new Live WebSocket connection. A tool response
    /// whose callId belongs to an older epoch must not be sent to the new
    /// session after a reconnect/resumption.
    func currentSessionEpoch() -> Int {
        stateLock.lock()
        defer { stateLock.unlock() }
        return connectionState.epoch
    }

    /// True while Live audio is queued or still playing. Calls that inject
    /// text with `turnComplete: true` should wait so they don't cut a sentence.
    func isPlaybackActive() -> Bool {
        stateLock.lock()
        defer { stateLock.unlock() }
        return pendingPlaybackBuffers > 0
            || Date().timeIntervalSinceReferenceDate < playbackCooldownUntil
    }

    /// Drops incoming Live audio for a short window (e.g. while a local TTS
    /// fallback is playing the result) to avoid speaking twice.
    func suppressPlayback(for seconds: TimeInterval) {
        stateLock.lock()
        suppressPlaybackUntil = max(
            suppressPlaybackUntil,
            Date().timeIntervalSinceReferenceDate + seconds
        )
        stateLock.unlock()
    }

    func sendImageSnapshot(_ jpegData: Data) {
        guard isConnected, isSetupComplete, !isDisconnecting, !jpegData.isEmpty else { return }
        touchActivity()
        let b64 = jpegData.base64EncodedString()
        sendJSON([
            "realtimeInput": [
                "video": [
                    "mimeType": "image/jpeg",
                    "data": b64,
                ],
            ],
        ])
        DispatchQueue.main.async { [weak self] in
            self?.onOutputTranscript?("📷 Foto enviada ao Gemini Live — pode falar sobre ela.")
        }
    }

    @discardableResult
    func sendClientCue(_ text: String) -> Bool {
        guard isConnected, isSetupComplete, !isDisconnecting, webSocketTask != nil else {
            return false
        }
        touchActivity()
        let payload: [String: Any] = [
            "clientContent": [
                "turns": [
                    [
                        "role": "user",
                        "parts": [["text": text]],
                    ],
                ],
                "turnComplete": true,
            ],
        ]
        sendJSON(payload)
        return true
    }

    @discardableResult
    func sendFunctionResponse(callId: String, name: String, result: String) -> Bool {
        guard isConnected, isSetupComplete, !isDisconnecting, webSocketTask != nil else {
            return false
        }
        let payload = GeminiLiveProtocol.functionResponsePayload(
            callId: callId,
            name: name,
            result: result
        )
        sendJSON(payload)
        return true
    }

    @discardableResult
    func sendToolResponse(callId: String, result: String, name: String = "executar_no_zerith") -> Bool {
        if name == "executar_no_zerith" {
            decrementToolCalls()
        }
        return sendFunctionResponse(callId: callId, name: name, result: result)
    }

    func disconnect(clearResumption: Bool = true) {
        disconnect(reason: nil, notify: false, clearResumption: clearResumption)
    }

    func interruptSpeechOnly() {
        audioQueue.async { [weak self] in
            self?.stopPlaybackNow()
        }
        accumulatedOutputTranscript = ""
        DispatchQueue.main.async { [weak self] in
            guard let self = self, self.isConnected, !self.isDisconnecting else { return }
            self.onAudioLevel?(0, 0, 0, 0)
            self.onPhaseChanged?(.listening, "Live · Ouvindo...")
        }
    }

    private func validResumptionHandle() -> String? {
        guard let handle = sessionResumptionHandle,
              !handle.isEmpty,
              let saved = resumptionSavedAt,
              Date().timeIntervalSince(saved) <= GeminiLiveClient.resumptionMaxAgeSeconds else {
            return nil
        }
        return handle
    }

    private func flushAudioStreamEndIfStreaming() {
        if isStreamingSpeech {
            isStreamingSpeech = false
            preRollChunks.removeAll()
            sendJSON([
                "realtimeInput": [
                    "audioStreamEnd": true,
                ],
            ])
        }
    }

    private func startNetworkMonitorIfNeeded() {
        guard pathMonitor == nil else { return }
        let monitor = NWPathMonitor()
        monitor.pathUpdateHandler = { [weak self] path in
            guard let self = self else { return }
            let satisfied = path.status == .satisfied
            let iface: String
            if path.usesInterfaceType(.wifi) {
                iface = "wifi"
            } else if path.usesInterfaceType(.cellular) {
                iface = "cellular"
            } else if path.usesInterfaceType(.wiredEthernet) {
                iface = "ethernet"
            } else {
                iface = "other"
            }
            let prevSatisfied = self.lastNetworkSatisfied
            let prevIface = self.lastInterfaceKind
            self.lastNetworkSatisfied = satisfied
            self.lastInterfaceKind = iface

            if !prevIface.isEmpty && satisfied && self.wantsAutoReconnect &&
                (!prevSatisfied || prevIface != iface) {
                self.scheduleAutoReconnect(reason: "Rede alterada (\(iface)) — reconectando Live...")
            }
        }
        pathMonitor = monitor
        monitor.start(queue: networkQueue)
    }

    private func stopNetworkMonitor() {
        pathMonitor?.cancel()
        pathMonitor = nil
        lastInterfaceKind = ""
    }

    private func scheduleAutoReconnect(reason: String) -> Bool {
        guard wantsAutoReconnect, reconnectAttempts < GeminiLiveClient.maxReconnectAttempts else {
            return false
        }
        let delay = GeminiLiveClient.reconnectBackoffSeconds[
            min(reconnectAttempts, GeminiLiveClient.reconnectBackoffSeconds.count - 1)
        ]
        reconnectAttempts += 1
        pendingReconnectWork?.cancel()
        let work = DispatchWorkItem { [weak self] in
            guard let self = self, self.wantsAutoReconnect else { return }
            self.onReconnectRequested?()
        }
        pendingReconnectWork = work
        DispatchQueue.main.async { [weak self] in
            self?.onPhaseChanged?(.thinking, reason)
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + delay, execute: work)
        return true
    }

    private func resetUsageCounters() {
        stateLock.lock()
        sessionStartedAt = nil
        sentAudioBytes = 0
        receivedAudioBytes = 0
        stateLock.unlock()
    }

    private func addSentAudioBytes(_ n: Int) {
        stateLock.lock()
        sentAudioBytes += Int64(n)
        stateLock.unlock()
    }

    private func addReceivedAudioBytes(_ n: Int) {
        stateLock.lock()
        receivedAudioBytes += Int64(n)
        stateLock.unlock()
    }

    private func startUsageTimer() {
        usageTimer?.invalidate()
        usageTimer = Timer.scheduledTimer(withTimeInterval: 1.0, repeats: true) { [weak self] _ in
            guard let self = self, self.isConnected, !self.isDisconnecting else { return }
            self.stateLock.lock()
            let started = self.sessionStartedAt
            let sent = Double(self.sentAudioBytes)
            let recv = Double(self.receivedAudioBytes)
            self.stateLock.unlock()
            guard let started = started else { return }
            let elapsed = max(0, Int(Date().timeIntervalSince(started)))
            // PCM16 16kHz mono = 32.000 B/s; PCM16 24kHz mono = 48.000 B/s; ~32 tokens/s.
            let inTokens = (sent / 32000.0) * 32.0
            let outTokens = (recv / 48000.0) * 32.0
            let usd = (inTokens * 3.0 + outTokens * 12.0) / 1_000_000.0
            let brl = usd * GeminiLiveClient.usdToBrl
            self.onUsageTick?(elapsed, brl)
        }
    }

    private func disconnect(
        reason: String?,
        notify: Bool,
        clearResumption: Bool = false,
        keepMic: Bool = false
    ) {
        if clearResumption {
            wantsAutoReconnect = false
            reconnectAttempts = 0
            pendingReconnectWork?.cancel()
            pendingReconnectWork = nil
            stopNetworkMonitor()
            resetUsageCounters()
            sessionResumptionHandle = nil
            resumptionSavedAt = nil
            isInterrupted = false
        }
        if isDisconnecting { return }
        isDisconnecting = true

        // A dropped socket comes back on its own: the microphone stays on, or
        // it could not be started again with the phone locked.
        let dropped = notify && reason != nil && wantsAutoReconnect && !clearResumption
        let holdMic = (keepMic || dropped) && isAudioRunning
        micHold = holdMic ? .reconnecting : .none
        closeSocket()
        wakeListener.disarm()
        audioQueue.async { [weak self] in
            guard let self = self else { return }
            if holdMic {
                self.stopPlaybackNow()
            } else {
                self.stopAudioEngineInternal()
            }
        }

        DispatchQueue.main.async { [weak self] in
            guard let self = self else { return }
            if !holdMic {
                self.removeAudioSessionObservers()
            }
            self.stopTimers()
            self.onAudioLevel?(0, 0, 0, 0)
            if notify && !self.didEmitDisconnect {
                self.didEmitDisconnect = true
                let auto = dropped && self.validResumptionHandle() != nil
                if auto && self.scheduleAutoReconnect(reason: "Reconectando Live...") {
                    self.isDisconnecting = false
                    return
                }
                if holdMic && self.isHandsFree() && WakeListener.isUsable {
                    self.isDisconnecting = false
                    self.enterStandby()
                    return
                }
                if holdMic {
                    self.micHold = .none
                    self.removeAudioSessionObservers()
                    self.audioQueue.async { [weak self] in
                        self?.stopAudioEngineInternal()
                    }
                }
                self.onDisconnected?(reason)
            }
            self.isDisconnecting = false
        }
    }

    private func closeSocket() {
        isConnected = false
        isSetupComplete = false
        let task = webSocketTask
        webSocketTask = nil
        task?.cancel(with: .normalClosure, reason: nil)
        let session = urlSession
        urlSession = nil
        session?.invalidateAndCancel()
    }

    private func stopTimers() {
        idleTimer?.invalidate()
        idleTimer = nil
        usageTimer?.invalidate()
        usageTimer = nil
        standbyTimer?.invalidate()
        standbyTimer = nil
    }

    // MARK: - Espera pelo nome (sem conexão, sem custo)

    /// Main thread. Closes the paid session and keeps the microphone on, on
    /// the device only, until the user says "Zerith".
    private func enterStandby() {
        guard isAudioRunning else {
            disconnect(reason: "Live pausado — toque para retomar", notify: true)
            return
        }
        wantsAutoReconnect = false
        reconnectAttempts = 0
        pendingReconnectWork?.cancel()
        pendingReconnectWork = nil
        stateLock.lock()
        heldAudio.removeAll()
        stateLock.unlock()
        didEmitDisconnect = false
        micHold = .standby
        closeSocket()
        stopTimers()
        audioQueue.async { [weak self] in
            self?.stopPlaybackNow()
        }
        wakeListener.onWake = { [weak self] in
            self?.wakeUp()
        }
        wakeListener.arm()
        standbyTimer = Timer.scheduledTimer(
            withTimeInterval: GeminiLiveClient.standbyMaxSeconds,
            repeats: false
        ) { [weak self] _ in
            self?.disconnect(reason: "Escuta encerrada após 2 horas sem uso", notify: true)
        }
        onAudioLevel?(0, 0, 0, 0)
        onStandby?(true)
        onPhaseChanged?(.idle, "Em espera · diga \"Zerith\"")
    }

    /// Main thread. Opens the session again; what is being said meanwhile is kept.
    func wakeUp() {
        if isInterrupted {
            resumeAfterInterruption()
            return
        }
        guard micHold == .standby else { return }
        wakeListener.disarm()
        standbyTimer?.invalidate()
        standbyTimer = nil
        micHold = .reconnecting
        wantsAutoReconnect = true
        onStandby?(false)
        onPhaseChanged?(.thinking, "Te ouvindo...")
        onReconnectRequested?()
        // The page that asks for the token may not answer.
        DispatchQueue.main.asyncAfter(deadline: .now() + 15) { [weak self] in
            guard let self = self, self.micHold == .reconnecting, self.webSocketTask == nil else { return }
            self.reconnectUnavailable()
        }
    }

    /// Main thread. No session could be opened. True when it went back to
    /// waiting for the name, so the plain microphone must not take over.
    @discardableResult
    func reconnectUnavailable() -> Bool {
        guard micHold != .none, isHandsFree(), WakeListener.isUsable else { return false }
        enterStandby()
        return true
    }

    /// What the user said since `date`, for checks that must not rest on the model.
    func userSpeech(since date: Date) -> String {
        let committed = lastCommittedInputAt > date ? lastCommittedInput : ""
        return "\(committed) \(accumulatedInputTranscript)"
    }

    /// Main thread. A phone call took the audio.
    private func pauseForInterruption() {
        isInterrupted = true
        wantsAutoReconnect = false
        pendingReconnectWork?.cancel()
        pendingReconnectWork = nil
        wakeListener.disarm()
        micHold = .none
        closeSocket()
        stopTimers()
        audioQueue.async { [weak self] in
            self?.stopAudioEngineInternal()
        }
        onStandby?(true)
        onAudioLevel?(0, 0, 0, 0)
        onPhaseChanged?(.idle, "Pausado pela ligação")
    }

    private func resumeAfterInterruption() {
        guard isInterrupted else { return }
        isInterrupted = false
        wantsAutoReconnect = true
        reconnectAttempts = 0
        onStandby?(false)
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.8) { [weak self] in
            guard let self = self, self.wantsAutoReconnect, !self.isInterrupted else { return }
            self.onReconnectRequested?()
            self.onInterruptionEnded?()
        }
    }

    // MARK: - URLSessionWebSocketDelegate

    func urlSession(
        _ session: URLSession,
        webSocketTask: URLSessionWebSocketTask,
        didOpenWithProtocol protocol: String?
    ) {
        guard webSocketTask === self.webSocketTask else { return }
        isConnected = true
        sendSetupMessage()
    }

    func urlSession(
        _ session: URLSession,
        webSocketTask: URLSessionWebSocketTask,
        didCloseWith closeCode: URLSessionWebSocketTask.CloseCode,
        reason: Data?
    ) {
        guard webSocketTask === self.webSocketTask else { return }
        let reasonText: String?
        if let reason = reason, let str = String(data: reason, encoding: .utf8), !str.isEmpty {
            reasonText = str
        } else if closeCode == .normalClosure {
            reasonText = nil
        } else {
            reasonText = "Conexão Live encerrada (\(closeCode.rawValue))."
        }
        disconnect(reason: reasonText, notify: true)
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
        guard let ws = self.webSocketTask, task === ws else { return }
        if isDisconnecting { return }
        let message = error?.localizedDescription ?? "Conexão Live perdida."
        DispatchQueue.main.async {
            self.onError?(message)
        }
        disconnect(reason: message, notify: true)
    }

    // MARK: - Protocolo BidiGenerateContentConstrained

    private func sendSetupMessage() {
        var promptText = GeminiLiveClient.systemPrompt
        let terms = activeContextualTerms.prefix(40).filter { !$0.isEmpty }
        if !terms.isEmpty {
            promptText += "\nClientes, equipamentos e termos conhecidos desta rede: \(terms.joined(separator: ", "))."
        }
        if !activeConversationContext.isEmpty {
            promptText += "\n\nContexto recente desta conversa (use para manter continuidade):\n\(activeConversationContext)"
        }
        var setupInner: [String: Any] = [
            "model": model,
            "generationConfig": [
                "responseModalities": ["AUDIO"],
                "speechConfig": [
                    "voiceConfig": [
                        "prebuiltVoiceConfig": [
                            "voiceName": voiceName,
                        ],
                    ],
                ],
            ],
            "systemInstruction": [
                "parts": [
                    ["text": promptText],
                ],
            ],
            "inputAudioTranscription": [String: Any](),
            "outputAudioTranscription": [String: Any](),
            "contextWindowCompression": [
                "triggerTokens": 12000,
                "slidingWindow": [
                    "targetTokens": 6000,
                ],
            ],
            "tools": [
                [
                    "functionDeclarations": [
                        [
                            "name": "executar_no_zerith",
                            "description": "Executa qualquer pedido técnico, de rede (OLTs/ONTs/GPON/PPPoE/VLAN/Parks/Huawei/ZTE/Fiberhome/MikroTik/BGP/OSPF/CGNAT/SNMP/Zabbix/Proxmox), liberar ONT, SSH, consulta de cliente/inventário, memória, arquivos, código ou ação no PC usando o agente completo Zerith — a mesma capacidade de execução do chat. Passe o pedido completo do usuário, sem resumir.",
                            "behavior": "NON_BLOCKING",
                            "parameters": [
                                "type": "OBJECT",
                                "properties": [
                                    "pedido": [
                                        "type": "STRING",
                                        "description": "Pedido completo do usuário para o Zerith executar, preservando cliente, equipamento, OLT, serial/posição, modelos e todos os detalhes.",
                                    ],
                                ],
                                "required": ["pedido"],
                            ],
                        ],
                        [
                            "name": "responder_aprovacao",
                            "description": "Aprova ou nega uma ação pendente do Zerith quando o usuário disser explicitamente 'aprovar'/'pode fazer'/'sim', 'aprovar sempre'/'pode sempre' (vale para a sessão) ou 'negar'/'cancelar'. Em ação crítica, use 'approve' somente depois que o usuário disser a palavra 'confirmo'.",
                            "behavior": "NON_BLOCKING",
                            "parameters": [
                                "type": "OBJECT",
                                "properties": [
                                    "decisao": [
                                        "type": "STRING",
                                        "description": "Use 'approve' para aprovar uma vez, 'approve_session' para aprovar sempre nesta sessão, ou 'deny' para negar/cancelar.",
                                    ],
                                ],
                                "required": ["decisao"],
                            ],
                        ],
                        [
                            "name": "cancelar_tarefa",
                            "description": "Cancela imediatamente a tarefa/turno em execução no Zerith (e qualquer pedido na fila) quando o usuário pedir para parar, cancelar ou abortar.",
                            "behavior": "NON_BLOCKING",
                            "parameters": [
                                "type": "OBJECT",
                                "properties": [String: Any](),
                            ],
                        ],
                        [
                            "name": "consultar_status_tarefa",
                            "description": "Consulta o que o Zerith está executando agora no PC e quantos pedidos estão na fila, para responder quando o usuário perguntar 'como está?', 'o que está fazendo?' ou 'e aí?'.",
                            "behavior": "NON_BLOCKING",
                            "parameters": [
                                "type": "OBJECT",
                                "properties": [String: Any](),
                            ],
                        ],
                        [
                            "name": "redirecionar_tarefa",
                            "description": "Envia uma instrução adicional ou correção para a tarefa que já está em execução no Zerith, sem cancelá-la (ex.: corrigir qual ONT/porta, perfil, VLAN ou cliente).",
                            "behavior": "NON_BLOCKING",
                            "parameters": [
                                "type": "OBJECT",
                                "properties": [
                                    "instrucao": [
                                        "type": "STRING",
                                        "description": "Instrução adicional/correção completa do usuário para incorporar na tarefa em andamento.",
                                    ],
                                ],
                                "required": ["instrucao"],
                            ],
                        ],
                        [
                            "name": "responder_pergunta",
                            "description": "Envia ao Zerith a resposta do usuário a uma pergunta de esclarecimento que pausou a tarefa, retomando a execução.",
                            "behavior": "NON_BLOCKING",
                            "parameters": [
                                "type": "OBJECT",
                                "properties": [
                                    "resposta": [
                                        "type": "STRING",
                                        "description": "Resposta completa do usuário à pergunta do Zerith, com os dados exatos (número, nome, opção etc.).",
                                    ],
                                ],
                                "required": ["resposta"],
                            ],
                        ],
                    ],
                ],
            ],
        ]
        if let handle = validResumptionHandle() {
            setupInner["sessionResumption"] = ["handle": handle]
        }
        sendJSON(["setup": setupInner])
    }

    private func sendJSON(_ object: [String: Any]) {
        guard let task = webSocketTask,
              JSONSerialization.isValidJSONObject(object),
              let data = try? JSONSerialization.data(withJSONObject: object, options: []),
              let text = String(data: data, encoding: .utf8) else {
            return
        }
        task.send(.string(text)) { [weak self] error in
            guard let self = self, let error = error, !self.isDisconnecting,
                  task === self.webSocketTask else { return }
            let msg = "Falha ao enviar áudio/mensagem ao Gemini Live: \(error.localizedDescription)"
            DispatchQueue.main.async {
                self.onError?(msg)
            }
            self.disconnect(reason: msg, notify: true)
        }
    }

    private func receiveNext() {
        guard let task = webSocketTask else { return }
        task.receive { [weak self] result in
            guard let self = self else { return }
            switch result {
            case .success(let message):
                switch message {
                case .string(let text):
                    if let data = text.data(using: .utf8) {
                        self.handleServerData(data)
                    }
                case .data(let data):
                    self.handleServerData(data)
                @unknown default:
                    break
                }
                if !self.isDisconnecting {
                    self.receiveNext()
                }
            case .failure(let error):
                // A socket this client closed itself is not a lost connection.
                if !self.isDisconnecting, task === self.webSocketTask {
                    let msg = error.localizedDescription
                    DispatchQueue.main.async {
                        self.onError?(msg)
                    }
                    self.disconnect(reason: msg, notify: true)
                }
            }
        }
    }

    private func handleServerData(_ data: Data) {
        guard let json = try? JSONSerialization.jsonObject(with: data, options: []) as? [String: Any] else {
            return
        }

        if let resumption = json["sessionResumptionUpdate"] as? [String: Any] {
            let resumable = (resumption["resumable"] as? Bool) ?? true
            if resumable, let handle = resumption["newHandle"] as? String, !handle.isEmpty {
                sessionResumptionHandle = handle
                resumptionSavedAt = Date()
            }
        }

        if json["setupComplete"] != nil {
            isSetupComplete = true
            reconnectAttempts = 0
            touchActivity()
            audioQueue.async { [weak self] in
                guard let self = self else { return }
                if !(self.isAudioRunning && self.audioEngine.isRunning) {
                    self.startAudioEngineInternal()
                }
                self.releaseHeldAudio()
            }
            DispatchQueue.main.async { [weak self] in
                guard let self = self else { return }
                self.installAudioSessionObservers()
                self.startIdleWatchdog()
                self.startUsageTimer()
                self.onPhaseChanged?(.listening, "Live · Ouvindo...")
            }
            return
        }

        if json["goAway"] != nil {
            // Reconexão proativa usando sessionResumptionHandle antes do servidor encerrar.
            DispatchQueue.main.async { [weak self] in
                self?.onGoAway?()
            }
            return
        }

        if let cancellation = json["toolCallCancellation"] as? [String: Any],
           let ids = cancellation["ids"] as? [String],
           !ids.isEmpty {
            // The tasks go on; each call is closed when its result is spoken.
            DispatchQueue.main.async { [weak self] in
                self?.onToolCallCancelled?(ids)
            }
            return
        }

        if let toolCall = json["toolCall"] as? [String: Any],
           let functionCalls = toolCall["functionCalls"] as? [[String: Any]] {
            for call in functionCalls {
                let name = (call["name"] as? String) ?? ""
                let callId = (call["id"] as? String) ?? UUID().uuidString
                if name == "executar_no_zerith" {
                    let args = (call["args"] as? [String: Any]) ?? [:]
                    let pedido = ((args["pedido"] as? String) ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
                    if !pedido.isEmpty {
                        incrementToolCalls()
                        DispatchQueue.main.async {
                            self.onPhaseChanged?(.acting, "Zerith executando...")
                            self.onToolCall?(callId, pedido)
                        }
                    } else {
                        sendToolResponse(callId: callId, result: "Erro: parâmetro 'pedido' vazio.")
                    }
                } else if name == "responder_aprovacao" {
                    let args = (call["args"] as? [String: Any]) ?? [:]
                    let raw = ((args["decisao"] as? String) ?? "")
                        .folding(options: [.diacriticInsensitive, .caseInsensitive], locale: Locale(identifier: "pt_BR"))
                        .trimmingCharacters(in: .whitespacesAndNewlines)
                    let normalized: String
                    if ["deny", "negar", "cancelar", "recusar", "nao"].contains(where: { raw.contains($0) }) {
                        normalized = "deny"
                    } else if ["approve_session", "sempre", "session", "sessao", "liberar sempre", "pode sempre"].contains(where: { raw.contains($0) }) {
                        normalized = "approve_session"
                    } else if ["approve", "aprovar", "pode", "sim", "confirmar", "ok"].contains(where: { raw.contains($0) }) {
                        normalized = "approve"
                    } else {
                        sendFunctionResponse(callId: callId, name: "responder_aprovacao", result: "Erro: informe 'approve', 'approve_session' ou 'deny'.")
                        continue
                    }
                    DispatchQueue.main.async {
                        self.onApprovalToolCall?(callId, normalized)
                    }
                } else if name == "cancelar_tarefa" {
                    sendFunctionResponse(callId: callId, name: "cancelar_tarefa", result: "Cancelamento solicitado.")
                    DispatchQueue.main.async {
                        self.onCancelTasks?()
                    }
                } else if name == "consultar_status_tarefa" {
                    DispatchQueue.main.async {
                        self.onTaskStatus?(callId)
                    }
                } else if name == "redirecionar_tarefa" {
                    let args = (call["args"] as? [String: Any]) ?? [:]
                    let instrucao = ((args["instrucao"] as? String) ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
                    if instrucao.isEmpty {
                        sendFunctionResponse(callId: callId, name: "redirecionar_tarefa", result: "Erro: instrução vazia.")
                    } else {
                        DispatchQueue.main.async {
                            self.onSteerTask?(callId, instrucao)
                        }
                    }
                } else if name == "responder_pergunta" {
                    let args = (call["args"] as? [String: Any]) ?? [:]
                    let resposta = ((args["resposta"] as? String) ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
                    if resposta.isEmpty {
                        sendFunctionResponse(callId: callId, name: "responder_pergunta", result: "Erro: resposta vazia.")
                    } else {
                        DispatchQueue.main.async {
                            self.onAnswerQuestion?(callId, resposta)
                        }
                    }
                }
            }
        }

        if let serverContent = json["serverContent"] as? [String: Any] {
            if let interrupted = serverContent["interrupted"] as? Bool, interrupted {
                audioQueue.async { [weak self] in
                    self?.stopPlaybackNow()
                }
                accumulatedOutputTranscript = ""
                DispatchQueue.main.async {
                    self.onAudioLevel?(0, 0, 0, 0)
                    self.onPhaseChanged?(.listening, "Live · Ouvindo...")
                }
                return
            }

            if let inputTx = serverContent["inputTranscription"] as? [String: Any],
               let chunk = inputTx["text"] as? String, !chunk.isEmpty {
                accumulatedInputTranscript += chunk
                let current = accumulatedInputTranscript.trimmingCharacters(in: .whitespacesAndNewlines)
                if !current.isEmpty {
                    DispatchQueue.main.async {
                        self.onInputTranscript?(current)
                    }
                }
            }

            if let outputTx = serverContent["outputTranscription"] as? [String: Any],
               let chunk = outputTx["text"] as? String, !chunk.isEmpty {
                accumulatedOutputTranscript += chunk
                let current = accumulatedOutputTranscript.trimmingCharacters(in: .whitespacesAndNewlines)
                if !current.isEmpty {
                    DispatchQueue.main.async {
                        self.onOutputTranscript?(current)
                    }
                }
            }

            if let modelTurn = serverContent["modelTurn"] as? [String: Any],
               let parts = modelTurn["parts"] as? [[String: Any]] {
                for part in parts {
                    guard let inlineData = part["inlineData"] as? [String: Any],
                          let b64 = inlineData["data"] as? String,
                          let mime = inlineData["mimeType"] as? String,
                          mime.lowercased().hasPrefix("audio/pcm"),
                          let pcmData = Data(base64Encoded: b64),
                          !pcmData.isEmpty else {
                        continue
                    }
                    audioQueue.async { [weak self] in
                        self?.enqueuePlaybackPCM24k(pcmData)
                    }
                }
            }

            if let turnComplete = serverContent["turnComplete"] as? Bool, turnComplete {
                let committedUser = accumulatedInputTranscript.trimmingCharacters(in: .whitespacesAndNewlines)
                let committedAssistant = accumulatedOutputTranscript.trimmingCharacters(in: .whitespacesAndNewlines)
                accumulatedInputTranscript = ""
                accumulatedOutputTranscript = ""
                lastCommittedInput = committedUser
                lastCommittedInputAt = Date()
                if !committedUser.isEmpty || !committedAssistant.isEmpty {
                    DispatchQueue.main.async { [weak self] in
                        self?.onTurnCommitted?(committedUser, committedAssistant)
                    }
                }
                audioQueue.async { [weak self] in
                    guard let self = self else { return }
                    let idle = !self.isPlaybackOrCooldownActive(now: Date().timeIntervalSinceReferenceDate)
                    if idle {
                        DispatchQueue.main.async {
                            if self.isConnected && !self.isDisconnecting {
                                self.onAudioLevel?(0, 0, 0, 0)
                                self.onPhaseChanged?(.listening, "Live · Ouvindo...")
                            }
                        }
                    }
                }
            }
        }
    }

    // MARK: - Áudio Full-Duplex (16 kHz entrada / 24 kHz saída)

    deinit {
        stopNetworkMonitor()
        removeAudioSessionObservers()
    }

    static func hasExternalAudioOutput() -> Bool {
        let outputs = AVAudioSession.sharedInstance().currentRoute.outputs
        for out in outputs {
            switch out.portType {
            case .bluetoothHFP, .bluetoothA2DP, .bluetoothLE, .headphones, .usbAudio, .carAudio:
                return true
            default:
                continue
            }
        }
        return false
    }

    private func installAudioSessionObservers() {
        removeAudioSessionObservers()
        let nc = NotificationCenter.default
        let interruptObs = nc.addObserver(
            forName: AVAudioSession.interruptionNotification,
            object: nil,
            queue: .main
        ) { [weak self] note in
            guard let self = self, !self.isDisconnecting else { return }
            let rawType = (note.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt) ?? 0
            guard let type = AVAudioSession.InterruptionType(rawValue: rawType) else { return }
            if type == .began {
                self.pauseForInterruption()
            } else {
                self.resumeAfterInterruption()
            }
        }
        let routeObs = nc.addObserver(
            forName: AVAudioSession.routeChangeNotification,
            object: nil,
            queue: .main
        ) { [weak self] note in
            guard let self = self, !self.isDisconnecting,
                  self.isSetupComplete || self.micHold != .none else { return }
            let rawReason = (note.userInfo?[AVAudioSessionRouteChangeReasonKey] as? UInt) ?? 0
            guard let reason = AVAudioSession.RouteChangeReason(rawValue: rawReason) else { return }
            if reason == .newDeviceAvailable || reason == .oldDeviceUnavailable {
                if self.micHold == .standby && !self.isHandsFree() {
                    // Headset gone: do not keep listening to the room.
                    self.disconnect(reason: "Fone desconectado — toque para retomar", notify: true)
                    return
                }
                self.audioQueue.async { [weak self] in
                    self?.startAudioEngineInternal()
                }
            }
        }
        audioObservers = [interruptObs, routeObs]
    }

    private func removeAudioSessionObservers() {
        let nc = NotificationCenter.default
        for obs in audioObservers {
            nc.removeObserver(obs)
        }
        audioObservers.removeAll()
    }

    private func configureAudioSession() throws {
        let session = AVAudioSession.sharedInstance()
        try session.setCategory(
            .playAndRecord,
            mode: .voiceChat,
            options: [.defaultToSpeaker, .allowBluetooth, .duckOthers]
        )
        try session.setActive(true, options: .notifyOthersOnDeactivation)
        if !GeminiLiveClient.hasExternalAudioOutput() {
            try? session.overrideOutputAudioPort(.speaker)
        }
    }

    private func startAudioEngineInternal() {
        guard isSetupComplete || micHold != .none, !isDisconnecting else { return }
        stopAudioEngineInternal()

        do {
            try configureAudioSession()
        } catch {
            DispatchQueue.main.async {
                self.onError?("Não foi possível configurar o áudio Full-Duplex.")
            }
            wantsAutoReconnect = false
            disconnect(reason: "Erro de áudio", notify: true)
            return
        }

        if !isPlayerAttached {
            audioEngine.attach(playerNode)
            isPlayerAttached = true
        }
        if let outFmt = outputFormat {
            audioEngine.connect(playerNode, to: audioEngine.mainMixerNode, format: outFmt)
        }

        let inputNode = audioEngine.inputNode
        try? inputNode.setVoiceProcessingEnabled(true)
        let inputFormat = inputNode.outputFormat(forBus: 0)
        guard inputFormat.sampleRate > 0, inputFormat.channelCount > 0,
              let targetFmt = captureTargetFormat else {
            DispatchQueue.main.async {
                self.onError?("Microfone indisponível neste aparelho.")
            }
            wantsAutoReconnect = false
            disconnect(reason: "Microfone indisponível", notify: true)
            return
        }

        micConverter = AVAudioConverter(from: inputFormat, to: targetFmt)
        inputNode.installTap(onBus: 0, bufferSize: 1024, format: inputFormat) { [weak self] buffer, _ in
            self?.handleMicBuffer(buffer)
        }
        isTapInstalled = true

        audioEngine.prepare()
        do {
            try audioEngine.start()
            isAudioRunning = true
            if !playerNode.isPlaying {
                playerNode.play()
            }
        } catch {
            stopAudioEngineInternal()
            DispatchQueue.main.async {
                self.onError?("Falha ao iniciar motor de áudio Live.")
            }
            wantsAutoReconnect = false
            disconnect(reason: "Erro ao iniciar áudio", notify: true)
        }
    }

    private func stopAudioEngineInternal() {
        clearPlaybackState()
        if isPlayerAttached {
            playerNode.stop()
            playerNode.reset()
        }
        if isTapInstalled {
            audioEngine.inputNode.removeTap(onBus: 0)
            isTapInstalled = false
        }
        if audioEngine.isRunning {
            audioEngine.stop()
        }
        audioEngine.reset()
        isAudioRunning = false
        micConverter = nil
        isStreamingSpeech = false
        preRollChunks.removeAll()
        vadSampleBuffer.removeAll()
        lastVadProbability = 0
        sileroVad?.reset()
    }

    private func stopPlaybackNow() {
        clearPlaybackState()
        if isPlayerAttached {
            playerNode.stop()
            playerNode.reset()
            if isAudioRunning && !playerNode.isPlaying {
                playerNode.play()
            }
        }
    }

    private func handleMicBuffer(_ buffer: AVAudioPCMBuffer) {
        let hold = micHold
        guard hold != .none || (isConnected && isSetupComplete && !isDisconnecting) else { return }

        // Mudo rápido do microfone (mantém áudio do Gemini funcionando).
        if isMicMuted {
            isStreamingSpeech = false
            preRollChunks.removeAll()
            return
        }

        if hold != .none {
            holdMicBuffer(buffer, awaitingName: hold == .standby)
            return
        }

        // Modo Push-to-Talk (PTT): só captura e envia enquanto o botão estiver pressionado.
        let pttMode = isPushToTalk
        let pttActive = isPttPressed
        if pttMode && !pttActive {
            preRollChunks.removeAll()
            return
        }

        // Bloqueia eco acústico no viva-voz mantendo mic mutado durante fala + cooldown (450ms).
        // Quando há fone/AirPods conectado (sem eco acústico), permite barge-in real por cima da fala!
        let now = Date().timeIntervalSinceReferenceDate
        let bands = VoiceEngine.computeFrequencyBands(from: buffer)
        if !pttMode && isPlaybackOrCooldownActive(now: now) {
            if GeminiLiveClient.hasExternalAudioOutput() {
                let bargeInGate = max(0.10, noiseFloor * 3.0)
                if bands.energy > bargeInGate {
                    stopPlaybackNow()
                    DispatchQueue.main.async {
                        self.onPhaseChanged?(.listening, "Live · Ouvindo...")
                    }
                } else {
                    isStreamingSpeech = false
                    preRollChunks.removeAll()
                    return
                }
            } else {
                isStreamingSpeech = false
                preRollChunks.removeAll()
                return
            }
        }

        if now - lastMicSendTime >= 0.03 {
            lastMicSendTime = now
            DispatchQueue.main.async {
                self.onAudioLevel?(bands.energy, bands.bass, bands.mid, bands.treble)
            }
        }

        guard let converted = convertMic(buffer), let channelPtr = converted.int16ChannelData?[0] else { return }

        let byteCount = Int(converted.frameLength) * MemoryLayout<Int16>.size
        let pcmData = Data(bytes: channelPtr, count: byteCount)
        let b64 = pcmData.base64EncodedString()

        if pttMode && pttActive {
            touchActivity()
            isStreamingSpeech = true
            addSentAudioBytes(byteCount)
            sendMicChunk(b64)
            return
        }

        let isHumanSpeech = detectSpeech(converted, energy: bands.energy)
        if isHumanSpeech {
            lastSpeechDetectedAt = now
            touchActivity()
            if !isStreamingSpeech {
                isStreamingSpeech = true
                for cached in preRollChunks {
                    addSentAudioBytes(byteCount)
                    sendMicChunk(cached)
                }
                preRollChunks.removeAll()
            }
            addSentAudioBytes(byteCount)
            sendMicChunk(b64)
        } else if isStreamingSpeech {
            if now - lastSpeechDetectedAt <= GeminiLiveClient.silenceHangover {
                addSentAudioBytes(byteCount)
                sendMicChunk(b64)
            } else {
                isStreamingSpeech = false
                sendJSON([
                    "realtimeInput": [
                        "audioStreamEnd": true,
                    ],
                ])
            }
        } else {
            preRollChunks.append(b64)
            if preRollChunks.count > GeminiLiveClient.maxPreRollChunks {
                preRollChunks.removeFirst(preRollChunks.count - GeminiLiveClient.maxPreRollChunks)
            }
        }
    }

    /// 16 kHz PCM16 mono, in a buffer of its own.
    private func convertMic(_ buffer: AVAudioPCMBuffer) -> AVAudioPCMBuffer? {
        guard let converter = micConverter, let targetFmt = captureTargetFormat else { return nil }
        let ratio = targetFmt.sampleRate / buffer.format.sampleRate
        let outFrames = AVAudioFrameCount(Double(buffer.frameLength) * ratio + 16.0)
        guard outFrames > 0,
              let converted = AVAudioPCMBuffer(pcmFormat: targetFmt, frameCapacity: outFrames) else {
            return nil
        }
        var didSupply = false
        var conversionError: NSError?
        converter.convert(to: converted, error: &conversionError) { _, outStatus in
            if didSupply {
                outStatus.pointee = .noDataNow
                return nil
            }
            didSupply = true
            outStatus.pointee = .haveData
            return buffer
        }
        return conversionError == nil && converted.frameLength > 0 ? converted : nil
    }

    /// Silero VAD neural (16 kHz / 576 samples = 36ms), que diferencia voz
    /// humana de ruído (ventoinha, vento), ou gate RMS adaptativo sem ele.
    private func detectSpeech(_ converted: AVAudioPCMBuffer, energy: Double) -> Bool {
        if let vad = sileroVad, let samples = converted.int16ChannelData?[0] {
            for i in 0..<Int(converted.frameLength) {
                vadSampleBuffer.append(Float(samples[i]) / 32768.0)
            }
            while vadSampleBuffer.count >= GeminiLiveClient.sileroChunkSize {
                let chunk = Array(vadSampleBuffer.prefix(GeminiLiveClient.sileroChunkSize))
                vadSampleBuffer.removeFirst(GeminiLiveClient.sileroChunkSize)
                if let p = try? vad.process(chunk) {
                    lastVadProbability = p
                }
            }
        }
        if energy < 0.14 {
            noiseFloor = noiseFloor * 0.95 + energy * 0.05
        }
        if sileroVad != nil {
            return lastVadProbability > 0.48 || energy > max(0.22, noiseFloor * 4.0)
        }
        return energy > max(0.055, noiseFloor * 2.4)
    }

    /// Without a socket the audio is kept on the device: a few seconds to send
    /// after reconnecting, or only the current sentence while waiting for the name.
    private func holdMicBuffer(_ buffer: AVAudioPCMBuffer, awaitingName: Bool) {
        guard let converted = convertMic(buffer), let samples = converted.int16ChannelData?[0] else { return }
        let now = Date().timeIntervalSinceReferenceDate
        let energy = VoiceEngine.computeFrequencyBands(from: buffer).energy
        let isSpeech = detectSpeech(converted, energy: energy)
        if isSpeech { lastSpeechDetectedAt = now }
        let quiet = now - lastSpeechDetectedAt > 1.5
        let limit = awaitingName && quiet ? GeminiLiveClient.heldSilenceMaxBytes : GeminiLiveClient.heldAudioMaxBytes
        let data = Data(bytes: samples, count: Int(converted.frameLength) * MemoryLayout<Int16>.size)
        stateLock.lock()
        heldAudio.append(data)
        var bytes = heldAudio.reduce(0) { $0 + $1.count }
        while bytes > limit, heldAudio.count > 1 {
            bytes -= heldAudio.removeFirst().count
        }
        stateLock.unlock()
        if awaitingName {
            wakeListener.feed(converted, isSpeech: isSpeech)
        }
    }

    /// Audio queue. The session is open: what was said meanwhile goes first.
    private func releaseHeldAudio() {
        stateLock.lock()
        let held = heldAudio
        heldAudio.removeAll()
        stateLock.unlock()
        let now = Date().timeIntervalSinceReferenceDate
        // Seconds of silence are not worth sending.
        if !held.isEmpty, now - lastSpeechDetectedAt < 8 {
            for chunk in held {
                addSentAudioBytes(chunk.count)
                sendMicChunk(chunk.base64EncodedString())
            }
            isStreamingSpeech = true
        }
        micHold = .none
    }

    private func sendMicChunk(_ b64: String) {
        sendJSON([
            "realtimeInput": [
                "audio": [
                    "mimeType": "audio/pcm;rate=16000",
                    "data": b64,
                ],
            ],
        ])
    }

    private func startIdleWatchdog() {
        idleTimer?.invalidate()
        idleTimer = Timer.scheduledTimer(withTimeInterval: 5.0, repeats: true) { [weak self] _ in
            guard let self = self, self.isConnected, !self.isDisconnecting else { return }
            let snapshot = self.readIdleSnapshot()
            if snapshot.activeTools == 0 && snapshot.pendingBuffers == 0 && snapshot.idleFor >= GeminiLiveClient.idleTimeoutSeconds {
                if self.isHandsFree() && WakeListener.isUsable {
                    self.enterStandby()
                    return
                }
                // On purpose: without this it would connect again right away.
                self.wantsAutoReconnect = false
                self.disconnect(
                    reason: "Live pausado por inatividade (economia de créditos) — toque para retomar",
                    notify: true
                )
            }
        }
    }

    private func enqueuePlaybackPCM24k(_ pcmData: Data) {
        guard isAudioRunning, !isMuted, !isDisconnecting, let outFmt = outputFormat else { return }
        let sampleCount = pcmData.count / MemoryLayout<Int16>.size
        guard sampleCount > 0,
              let buffer = AVAudioPCMBuffer(pcmFormat: outFmt, frameCapacity: AVAudioFrameCount(sampleCount)),
              let dst = buffer.floatChannelData?[0] else {
            return
        }
        let now = Date().timeIntervalSinceReferenceDate
        stateLock.lock()
        let suppressed = now < suppressPlaybackUntil
        var plannedStart = now
        if !suppressed {
            playedChunkCount += 1
            // Estimate when this chunk actually starts playing (queue ahead of it).
            let duration = Double(sampleCount) / 24000.0
            plannedStart = max(now, estimatedPlayoutEnd)
            estimatedPlayoutEnd = plannedStart + duration
        }
        stateLock.unlock()
        if suppressed { return }
        buffer.frameLength = AVAudioFrameCount(sampleCount)

        pcmData.withUnsafeBytes { rawBytes in
            let src = rawBytes.bindMemory(to: Int16.self)
            for i in 0..<sampleCount {
                let sample = Int16(littleEndian: src[i])
                dst[i] = Float(sample) / 32768.0
            }
        }

        let bands = VoiceEngine.computeFrequencyBands(from: buffer)
        addReceivedAudioBytes(pcmData.count)
        markPlaybackStarted()
        // Drive the orb at the estimated audible playback start instead of
        // when the chunk arrives buffered from the websocket.
        let delay = max(0, plannedStart - Date().timeIntervalSinceReferenceDate)
        let emitLevel = { [weak self] in
            guard let self = self, self.isConnected, !self.isDisconnecting else { return }
            self.onPhaseChanged?(.speaking, "Live · Falando...")
            self.onAudioLevel?(bands.energy, bands.bass, bands.mid, bands.treble)
        }
        if delay > 0.02 {
            DispatchQueue.main.asyncAfter(deadline: .now() + delay, execute: emitLevel)
        } else {
            DispatchQueue.main.async(execute: emitLevel)
        }

        if !playerNode.isPlaying {
            playerNode.play()
        }
        playerNode.scheduleBuffer(buffer) { [weak self] in
            guard let self = self else { return }
            self.audioQueue.async {
                let remaining = self.markPlaybackBufferFinished()
                if remaining == 0 {
                    DispatchQueue.main.async {
                        if self.isConnected && !self.isDisconnecting {
                            self.onAudioLevel?(0, 0, 0, 0)
                            self.onPhaseChanged?(.listening, "Live · Ouvindo...")
                        }
                    }
                }
            }
        }
    }
}
