import Accelerate
import AVFoundation
import Combine
import Foundation
import Speech
import UIKit

/// Estados visuais e operacionais do Modo de Voz nativo (iOS 16+).
enum VoicePhase: String {
    case idle
    case listening
    case thinking
    case acting
    case speaking
    case approval
    case error
}

/// Dados de uma aprovação pendente exibida dentro do overlay de voz.
struct VoiceApprovalRequest: Equatable {
    let turnId: String
    let approvalId: Int
    let title: String
    let detail: String
    let allowVoiceConfirm: Bool
    /// Runs only after the user says "confirmo".
    let critical: Bool
    let speech: String
}

/// Ação de ferramenta em andamento/concluída exibida no card ao vivo do orb.
struct VoiceToolActivity: Identifiable, Equatable {
    let id: String
    let name: String
    let summary: String
    let status: String
}

/// Entrada no histórico contínuo exibido dentro da própria tela de Voz.
struct VoiceFeedEntry: Identifiable, Equatable {
    let id: String
    let role: String // "user" ou "assistant"
    let text: String
}

/// Motor nativo de voz do Zerith iOS:
/// - STT em tempo real (`AVAudioEngine` + `SFSpeechRecognizer`, `pt-BR`, reconhecedor Siri na nuvem);
/// - Nível de áudio suavizado (RMS 0...1) para animar o orb em 60/120 fps;
/// - VAD simples de silêncio (~1,65 s após fala) para envio automático;
/// - TTS em fila de frases (`AVSpeechSynthesizer` / `AVAudioPlayer`) com roteamento consistente no alto-falante.
final class VoiceEngine: NSObject, ObservableObject {
    @Published var phase: VoicePhase = .idle
    /// Início da tarefa atual (thinking/acting/approval) para mostrar o tempo decorrido no orb.
    @Published var taskStartedAt: Date?
    @Published var statusText: String = "Toque para falar"
    @Published var transcript: String = ""
    @Published var spokenCaption: String = ""
    @Published var errorMessage: String?
    @Published var audioLevel: Double = 0
    @Published var bassLevel: Double = 0
    @Published var midLevel: Double = 0
    @Published var trebleLevel: Double = 0
    @Published var isMuted: Bool = false
    @Published var isMicMuted: Bool = false
    @Published var isPushToTalk: Bool = false
    @Published var isPttPressed: Bool = false
    @Published var continuousMode: Bool = false
    @Published var isHoldToTalk: Bool = false
    @Published var isLiveModeActive: Bool = false
    @Published var isReconnectingLive: Bool = false
    /// Waiting for the name "Zerith", or paused by a phone call.
    @Published var isLiveStandby: Bool = false
    @Published var liveElapsedSeconds: Int = 0
    @Published var liveEstimatedCostBrl: Double = 0
    @Published var activeTools: [VoiceToolActivity] = []
    @Published var conversationFeed: [VoiceFeedEntry] = []
    @Published var turnMode: String = "default"
    @Published var orbStyle: String = "fluid"
    @Published var narrationMode: String = "quiet"
    @Published var approval: VoiceApprovalRequest?

    /// Atualizado pelo `VoiceOrbOverlay` para evitar reabrir o microfone com o orb fechado.
    var isOverlayExpanded: Bool = false

    /// Callbacks conectados pelo `AppModel` para despachar eventos ao JS.
    var onFinalTranscript: ((String) -> Void)?
    var onFinalAudio: ((String, String, String) -> Void)?
    var onInterrupt: (() -> Void)?
    var onSpeechDone: (() -> Void)?
    var onApprovalDecision: ((String, Int, String) -> Void)?
    var onContinuousModeChanged: ((Bool) -> Void)?
    var onOpenSession: (() -> Void)?
    var onLiveStartRequested: (() -> Void)?
    var onLiveToolCall: ((String, String) -> Void)?
    var onLiveToolCallCancelled: (([String]) -> Void)?
    var onLiveCancelTasks: (() -> Void)?
    var onLiveTaskStatus: ((String) -> Void)?
    var onLiveSteerTask: ((String, String) -> Void)?
    var onLiveAnswerQuestion: ((String, String) -> Void)?
    var onLiveGoAway: (() -> Void)?
    var onLiveDisconnected: ((String?) -> Void)?
    var onOrbStyleChanged: ((String) -> Void)?

    /// Quando `true`, grava também o clip `.m4a` para transcrição via OpenRouter STT.
    var useCloudStt: Bool = false
    /// Quando `true`, ao tocar para falar o shell pede ao JS um token efêmero Gemini Live.
    var preferGeminiLive: Bool = false

    private let liveClient = GeminiLiveClient()
    private var dynamicContextualTerms: [String] = []

    private let speechRecognizer: SFSpeechRecognizer? =
        SFSpeechRecognizer(locale: Locale(identifier: "pt-BR")) ?? SFSpeechRecognizer()
    private let audioEngine = AVAudioEngine()
    private let synthesizer = AVSpeechSynthesizer()
    private var audioPlayer: AVAudioPlayer?
    private var audioQueue: [Data] = []
    private var isPlayingAudio = false
    private var liveSpeechWatchdog: DispatchWorkItem?
    private var pendingLiveCue: String?
    private var pendingLiveCueWork: DispatchWorkItem?
    private var liveToolEpochs: [String: Int] = [:]
    private var recordingFile: AVAudioFile?
    private var recordedAudioURL: URL?
    private let recordFileLock = NSLock()
    private var isListeningForApproval = false
    private var pendingVoiceApprovalListen = false
    private var approvalShownAt = Date.distantPast
    private var approvalRetries = 0
    /// Results that arrived during a phone call.
    private var speechAfterCall: [String] = []
    private static let maxApprovalRetries = 3

    private var recognitionRequest: SFSpeechAudioBufferRecognitionRequest?
    private var recognitionTask: SFSpeechRecognitionTask?
    private var speechQueue: [String] = []
    private var isSynthesizing = false
    private var isTapInstalled = false

    // Controle de VAD adaptativo (evita ruído ambiente travar o envio automático)
    private var hasHeardSpeech = false
    private var lastVoiceAt: Date = Date()
    private var lastTranscriptChangeAt: Date = Date()
    private var captureStartedAt: Date = Date()
    private var noiseFloor: Double = 0.03
    private var committedTranscript: String = ""
    private var lastTranscriptText: String = ""
    private var silenceTimer: Timer?
    private var finalizing = false

    // Envelope sintético leve enquanto o TTS fala (para animar o orb)
    private var speakWaveTimer: Timer?
    private var speakWavePhase: Double = 0

    // Configurações de VAD
    private static let silenceTimeout: TimeInterval = 1.45
    private static let startupSilenceTimeout: TimeInterval = 6.0
    private static let maxRecordDuration: TimeInterval = 40.0

    private static let contextualTerms: [String] = [
        "Zerith", "ONT", "OLT", "GPON", "PPPoE", "VLAN",
        "Parks", "Huawei", "ZTE", "Fiberhome", "MikroTik",
        "BGP", "OSPF", "CGNAT", "SNMP", "Zabbix", "Proxmox",
        "Amauri", "aprovar", "cancelar",
    ]

    /// Mantém a sessão consistentemente em `.playAndRecord` (evita o bug do iOS
    /// onde alternar `.measurement` <-> `.playback` silencia o TTS ou joga o áudio
    /// para a cápsula de ouvido em aparelhos reais).
    private func configureAudioSessionForVoice(preferSpeaker: Bool) throws {
        let audioSession = AVAudioSession.sharedInstance()
        try audioSession.setCategory(
            .playAndRecord,
            mode: .default,
            options: [.defaultToSpeaker, .allowBluetooth, .duckOthers]
        )
        try audioSession.setActive(true, options: .notifyOthersOnDeactivation)
        if preferSpeaker && !GeminiLiveClient.hasExternalAudioOutput() {
            try? audioSession.overrideOutputAudioPort(.speaker)
        }
    }

    override init() {
        super.init()
        synthesizer.delegate = self
        wireLiveCallbacks()
    }

    private func wireLiveCallbacks() {
        liveClient.isHandsFree = { [weak self] in
            guard let self = self, !self.isPushToTalk else { return false }
            return self.continuousMode || GeminiLiveClient.hasExternalAudioOutput()
        }
        liveClient.onStandby = { [weak self] waiting in
            guard let self = self else { return }
            self.isLiveStandby = waiting
            // In a pocket the screen may turn off.
            UIApplication.shared.isIdleTimerDisabled = !waiting && self.isLiveModeActive
        }
        liveClient.onInterruptionEnded = { [weak self] in
            guard let self = self else { return }
            let waiting = self.speechAfterCall
            self.speechAfterCall.removeAll()
            waiting.forEach { self.enqueueSpeech($0) }
        }
        liveClient.onPhaseChanged = { [weak self] newPhase, status in
            guard let self = self, self.isLiveModeActive else { return }
            if self.approval != nil && newPhase != .approval {
                return
            }
            self.phase = newPhase
            self.statusText = status
        }
        liveClient.onInputTranscript = { [weak self] text in
            guard let self = self, self.isLiveModeActive else { return }
            self.transcript = text
        }
        liveClient.onOutputTranscript = { [weak self] text in
            guard let self = self, self.isLiveModeActive else { return }
            self.spokenCaption = text
        }
        liveClient.onTurnCommitted = { [weak self] userText, assistantText in
            guard let self = self else { return }
            self.appendFeed(role: "user", text: userText)
            self.appendFeed(role: "assistant", text: assistantText)
        }
        liveClient.onAudioLevel = { [weak self] energy, bass, mid, treble in
            guard let self = self, self.isLiveModeActive else { return }
            let alpha = energy > self.audioLevel ? 0.42 : 0.18
            self.audioLevel = self.audioLevel * (1.0 - alpha) + energy * alpha
            self.bassLevel = self.bassLevel * (1.0 - alpha) + bass * alpha
            self.midLevel = self.midLevel * (1.0 - alpha) + mid * alpha
            self.trebleLevel = self.trebleLevel * (1.0 - alpha) + treble * alpha
        }
        liveClient.onToolCall = { [weak self] callId, pedido in
            guard let self = self else { return }
            self.liveToolEpochs[callId] = self.liveClient.currentSessionEpoch()
            self.onLiveToolCall?(callId, pedido)
        }
        liveClient.onCancelTasks = { [weak self] in
            guard let self = self else { return }
            self.onLiveCancelTasks?()
        }
        liveClient.onTaskStatus = { [weak self] callId in
            guard let self = self else { return }
            self.onLiveTaskStatus?(callId)
        }
        liveClient.onSteerTask = { [weak self] callId, instrucao in
            guard let self = self else { return }
            self.onLiveSteerTask?(callId, instrucao)
        }
        liveClient.onAnswerQuestion = { [weak self] callId, resposta in
            guard let self = self else { return }
            self.onLiveAnswerQuestion?(callId, resposta)
        }
        liveClient.onApprovalToolCall = { [weak self] callId, decisao in
            guard let self = self else { return }
            let said = self.liveClient.userSpeech(since: self.approvalShownAt)
            guard let current = self.approval else {
                self.liveClient.sendFunctionResponse(
                    callId: callId,
                    name: "responder_aprovacao",
                    result: "Não há nenhuma aprovação pendente no momento."
                )
                return
            }
            if decisao == "deny" {
                self.respondApproval("deny")
                self.liveClient.sendFunctionResponse(
                    callId: callId,
                    name: "responder_aprovacao",
                    result: "Ação negada e cancelada."
                )
            } else if current.allowVoiceConfirm && current.critical
                && VoiceConsent.decide(said, critical: true) != "approve" {
                // Checked against what was heard, not against the model's word.
                self.liveClient.sendFunctionResponse(
                    callId: callId,
                    name: "responder_aprovacao",
                    result: "Ação crítica ainda não aprovada: peça para o usuário dizer a palavra confirmo."
                )
            } else if current.allowVoiceConfirm {
                if decisao == "approve_session" && !current.critical {
                    self.respondApproval("approve_session")
                    self.liveClient.sendFunctionResponse(
                        callId: callId,
                        name: "responder_aprovacao",
                        result: "Ação aprovada por voz para toda a sessão; o Zerith está executando."
                    )
                } else {
                    self.respondApproval("approve")
                    self.liveClient.sendFunctionResponse(
                        callId: callId,
                        name: "responder_aprovacao",
                        result: "Ação aprovada por voz; o Zerith está executando."
                    )
                }
            } else {
                self.liveClient.sendFunctionResponse(
                    callId: callId,
                    name: "responder_aprovacao",
                    result: "A aprovação por voz está desligada nos Ajustes; confirme no botão da tela do iPhone."
                )
            }
        }
        liveClient.onToolCallCancelled = { [weak self] ids in
            guard let self = self else { return }
            // Gemini closes its open calls when the user speaks over it. The
            // task goes on, and an old epoch makes its result be spoken here.
            for id in ids where self.liveToolEpochs[id] != nil {
                self.liveToolEpochs[id] = -1
            }
            self.onLiveToolCallCancelled?(ids)
        }
        liveClient.onGoAway = { [weak self] in
            guard let self = self else { return }
            self.isReconnectingLive = true
            self.onLiveGoAway?()
        }
        liveClient.onReconnectRequested = { [weak self] in
            guard let self = self else { return }
            self.isReconnectingLive = true
            self.onLiveGoAway?()
        }
        liveClient.onUsageTick = { [weak self] elapsed, brl in
            guard let self = self else { return }
            self.liveElapsedSeconds = elapsed
            self.liveEstimatedCostBrl = brl
            if self.isReconnectingLive {
                self.isReconnectingLive = false
            }
        }
        liveClient.onError = { [weak self] message in
            guard let self = self, self.isLiveModeActive else { return }
            self.errorMessage = message
        }
        liveClient.onDisconnected = { [weak self] reason in
            guard let self = self else { return }
            let wasLive = self.isLiveModeActive
            self.liveSpeechWatchdog?.cancel()
            self.liveSpeechWatchdog = nil
            self.isLiveModeActive = false
            self.isLiveStandby = false
            self.speechAfterCall.removeAll()
            self.isReconnectingLive = false
            self.isPttPressed = false
            UIApplication.shared.isIdleTimerDisabled = false
            self.audioLevel = 0
            self.bassLevel = 0
            self.midLevel = 0
            self.trebleLevel = 0
            if wasLive {
                self.phase = reason == nil ? .idle : .error
                self.statusText = reason == nil ? "Toque para falar" : "Live desconectado"
                if let reason = reason, !reason.isEmpty {
                    self.errorMessage = reason
                }
                self.onLiveDisconnected?(reason)
            }
        }
    }

    deinit {
        liveClient.disconnect()
        stopListeningInternal(clearTranscript: false)
        cancelSpeechInternal()
    }

    // MARK: - Gemini Live (Full-Duplex)

    func appendFeed(role: String, text: String) {
        let clean = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !clean.isEmpty else { return }
        if let last = conversationFeed.last, last.role == role, last.text == clean {
            return
        }
        let clipped = clean.count > 320 ? String(clean.prefix(320)) + "…" : clean
        conversationFeed.append(VoiceFeedEntry(id: UUID().uuidString, role: role, text: clipped))
        if conversationFeed.count > 20 {
            conversationFeed.removeFirst(conversationFeed.count - 20)
        }
    }

    func startGeminiLive(
        wsUrl: String,
        model: String,
        voiceName: String,
        conversationContext: String = "",
        initialFeed: [VoiceFeedEntry] = []
    ) {
        DispatchQueue.main.async {
            if self.conversationFeed.isEmpty && !initialFeed.isEmpty {
                self.conversationFeed = Array(initialFeed.suffix(20))
            }
            self.errorMessage = nil
            // Coming back to a session: a pending approval and a sentence
            // being spoken belong to the task that is still running.
            if !self.isLiveModeActive {
                self.approval = nil
                self.cancelSpeechInternal()
                self.stopListeningInternal(clearTranscript: true)
            }
            if SFSpeechRecognizer.authorizationStatus() == .notDetermined,
               UIApplication.shared.applicationState == .active {
                // Needed to wait for the name "Zerith" with the session closed.
                SFSpeechRecognizer.requestAuthorization { _ in }
            }
            let session = AVAudioSession.sharedInstance()
            session.requestRecordPermission { [weak self] micGranted in
                guard let self = self else { return }
                DispatchQueue.main.async {
                    guard micGranted else {
                        self.isLiveModeActive = false
                        self.phase = .error
                        self.statusText = "Permissão necessária"
                        self.errorMessage = "Acesso ao microfone negado. Ative em Ajustes > Zerith."
                        self.triggerHaptic(.error)
                        return
                    }
                    self.liveClient.isMuted = self.isMuted
                    self.liveClient.isMicMuted = self.isMicMuted
                    self.liveClient.isPushToTalk = self.isPushToTalk
                    self.liveClient.isPttPressed = false
                    self.isPttPressed = false
                    self.isLiveModeActive = true
                    self.isReconnectingLive = false
                    self.isLiveStandby = false
                    UIApplication.shared.isIdleTimerDisabled = true
                    self.phase = self.approval == nil ? .thinking : .approval
                    self.statusText = "Conectando Live..."
                    self.spokenCaption = ""
                    self.liveClient.connect(
                        wsUrl: wsUrl,
                        model: model,
                        voiceName: voiceName,
                        contextualTerms: self.mergedContextualStrings(),
                        conversationContext: conversationContext
                    )
                    self.triggerHaptic(.light)
                }
            }
        }
    }

    func sendGeminiToolResponse(
        callId: String,
        result: String,
        toolName: String = "executar_no_zerith",
        silentFallback: Bool = false
    ) {
        liveSpeechWatchdog?.cancel()
        liveSpeechWatchdog = nil
        clearPendingLiveCue()
        let callEpoch = liveToolEpochs.removeValue(forKey: callId)
        if let callEpoch = callEpoch, callEpoch != liveClient.currentSessionEpoch() {
            // The Live socket reconnected while the agent was working. The
            // callId belongs to the old session, so don't send it to the new
            // one; speak the result locally instead.
            liveClient.abandonToolCall()
            if silentFallback { return }
            liveClient.suppressPlayback(for: 8.0)
            speakLiveResultLocally(result)
            return
        }
        let baseline = liveClient.playbackChunkCount()
        if !liveClient.sendToolResponse(callId: callId, result: result, name: toolName) {
            // Se o WebSocket Live caiu ou reconectou durante a execução do Zerith,
            // nunca descarte a resposta: mostre na legenda e fale localmente.
            if !silentFallback {
                speakLiveResultLocally(result)
            }
            return
        }
        if toolName == "cancelar_tarefa" || silentFallback {
            return
        }
        // O Gemini Live deveria anunciar o resultado, mas se ficar em silêncio
        // (toolResponse ignorada, modelo mudo etc.) fala localmente para o
        // usuário nunca ficar sem resposta.
        let work = DispatchWorkItem { [weak self] in
            guard let self = self, self.isLiveModeActive, !self.isMuted else { return }
            if self.liveClient.playbackChunkCount() == baseline
                && !self.isPlayingAudio && !self.isSynthesizing {
                self.liveClient.suppressPlayback(for: 8.0)
                self.speakLiveResultLocally(result)
            }
        }
        liveSpeechWatchdog = work
        DispatchQueue.main.asyncAfter(deadline: .now() + 1.8, execute: work)
    }

    private func speakLiveResultLocally(_ result: String) {
        DispatchQueue.main.async {
            self.clearPendingLiveCue()
            let clean = result.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !clean.isEmpty else { return }
            self.appendFeed(role: "assistant", text: clean)
            self.spokenCaption = clean
            self.phase = .speaking
            self.statusText = "Resultado do Zerith"
            self.enqueueSpeech(clean)
        }
    }

    func interruptLiveSpeechOnly() {
        liveClient.interruptSpeechOnly()
    }

    func sendLiveCue(_ text: String) {
        guard isLiveModeActive else { return }
        let clean = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !clean.isEmpty else { return }
        // Status cues são marcos factuais (não um loop de relógio). Se o modelo
        // ainda estiver falando, guarda só o mais recente para tocar assim que
        // a reprodução terminar, com TTL curto para não falar coisa velha.
        if !liveClient.isConnected {
            speakCueLocally(clean)
            return
        }
        if liveClient.isPlaybackActive() {
            pendingLiveCue = clean
            schedulePendingLiveCue(attempt: 0)
            return
        }
        clearPendingLiveCue()
        liveClient.sendClientCue(clean)
    }

    /// The session is closed or coming back: says the quoted text of the cue here.
    private func speakCueLocally(_ cue: String) {
        let parts = cue.components(separatedBy: "\"")
        guard parts.count >= 3 else { return }
        enqueueSpeech(parts[1])
    }

    /// Opens the Live session again, by a tap or after a result was spoken.
    func wakeLive() {
        guard isLiveModeActive else { return }
        liveClient.wakeUp()
    }

    /// The page could not open a Live session.
    func liveUnavailable() {
        DispatchQueue.main.async {
            if self.isLiveModeActive && self.liveClient.reconnectUnavailable() {
                self.triggerHaptic(.warning)
                return
            }
            self.stopGeminiLive()
            self.startListeningFallback()
        }
    }

    private func clearPendingLiveCue() {
        pendingLiveCueWork?.cancel()
        pendingLiveCueWork = nil
        pendingLiveCue = nil
    }

    private func schedulePendingLiveCue(attempt: Int) {
        pendingLiveCueWork?.cancel()
        guard attempt < 8 else {
            clearPendingLiveCue()
            return
        }
        let work = DispatchWorkItem { [weak self] in
            guard let self = self, self.isLiveModeActive, let text = self.pendingLiveCue else { return }
            if self.liveClient.isPlaybackActive() {
                self.schedulePendingLiveCue(attempt: attempt + 1)
                return
            }
            self.clearPendingLiveCue()
            self.liveClient.sendClientCue(text)
        }
        pendingLiveCueWork = work
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.45, execute: work)
    }

    private func sendLiveCueWhenIdle(_ text: String, attempt: Int = 0, completion: (() -> Void)? = nil) {
        guard isLiveModeActive else { return }
        if liveClient.isPlaybackActive() && attempt < 5 {
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.7) { [weak self] in
                self?.sendLiveCueWhenIdle(text, attempt: attempt + 1, completion: completion)
            }
            return
        }
        clearPendingLiveCue()
        liveClient.sendClientCue(text)
        completion?()
    }

    func sendLiveImageSnapshot(_ jpegData: Data) {
        liveClient.sendImageSnapshot(jpegData)
        triggerHaptic(.light)
    }

    func toggleMicMute() {
        isMicMuted.toggle()
        liveClient.isMicMuted = isMicMuted
        triggerHaptic(.light)
    }

    func togglePushToTalk() {
        isPushToTalk.toggle()
        isPttPressed = false
        liveClient.isPushToTalk = isPushToTalk
        liveClient.isPttPressed = false
        triggerHaptic(.light)
    }

    func setPttPressed(_ pressed: Bool) {
        guard isPushToTalk, isLiveModeActive else { return }
        if isPttPressed != pressed {
            isPttPressed = pressed
            liveClient.isPttPressed = pressed
            triggerHaptic(pressed ? .medium : .light)
            if pressed {
                phase = .listening
                statusText = "PTT · Ouvindo..."
            } else {
                phase = .thinking
                statusText = "Live · Processando..."
            }
        }
    }

    func setToolActivity(_ tools: [VoiceToolActivity]) {
        DispatchQueue.main.async {
            self.activeTools = tools
        }
    }

    func stopGeminiLive(clearResumption: Bool = true) {
        DispatchQueue.main.async {
            self.liveSpeechWatchdog?.cancel()
            self.liveSpeechWatchdog = nil
            self.clearPendingLiveCue()
            self.liveClient.disconnect(clearResumption: clearResumption)
            if clearResumption {
                self.liveElapsedSeconds = 0
                self.liveEstimatedCostBrl = 0
                self.activeTools = []
            }
            self.isReconnectingLive = false
            self.isLiveStandby = false
            self.speechAfterCall.removeAll()
            self.isPttPressed = false
            if self.isLiveModeActive {
                self.isLiveModeActive = false
                UIApplication.shared.isIdleTimerDisabled = false
                self.audioLevel = 0
                self.bassLevel = 0
                self.midLevel = 0
                self.trebleLevel = 0
                if self.phase != .approval {
                    self.phase = .idle
                    self.statusText = "Toque para falar"
                }
            }
        }
    }

    // MARK: - Permissões e captura

    func startListeningFallback() {
        DispatchQueue.main.async {
            self.errorMessage = nil
            self.approval = nil
            self.cancelSpeechInternal()
            self.requestPermissions { [weak self] granted, message in
                guard let self = self else { return }
                DispatchQueue.main.async {
                    if granted {
                        self.beginCapture()
                    } else {
                        self.phase = .error
                        self.statusText = "Permissão necessária"
                        self.errorMessage = message ?? "Permita microfone e reconhecimento de fala nos Ajustes do iOS."
                        self.triggerHaptic(.error)
                    }
                }
            }
        }
    }

    func startListening() {
        DispatchQueue.main.async {
            if self.preferGeminiLive && !self.isHoldToTalk && !self.isListeningForApproval {
                if self.isLiveModeActive { return }
                self.errorMessage = nil
                self.approval = nil
                self.cancelSpeechInternal()
                self.phase = .thinking
                self.statusText = "Iniciando Live..."
                self.onLiveStartRequested?()
                return
            }
            self.errorMessage = nil
            self.approval = nil
            self.cancelSpeechInternal()
            self.requestPermissions { [weak self] granted, message in
                guard let self = self else { return }
                DispatchQueue.main.async {
                    if granted {
                        self.beginCapture()
                    } else {
                        self.phase = .error
                        self.statusText = "Permissão necessária"
                        self.errorMessage = message ?? "Permita microfone e reconhecimento de fala nos Ajustes do iOS."
                        self.triggerHaptic(.error)
                    }
                }
            }
        }
    }

    private func requestPermissions(completion: @escaping (Bool, String?) -> Void) {
        let session = AVAudioSession.sharedInstance()
        session.requestRecordPermission { micGranted in
            guard micGranted else {
                completion(false, "Acesso ao microfone negado. Ative em Ajustes > Zerith.")
                return
            }
            SFSpeechRecognizer.requestAuthorization { status in
                switch status {
                case .authorized:
                    completion(true, nil)
                case .denied, .restricted:
                    completion(false, "Reconhecimento de fala negado. Ative em Ajustes > Zerith.")
                case .notDetermined:
                    completion(false, "Autorização de fala pendente.")
                @unknown default:
                    completion(false, "Reconhecimento de fala indisponível.")
                }
            }
        }
    }

    func setDynamicContextualTerms(_ rawTerms: [String]) {
        var seen = Set<String>()
        var cleaned: [String] = []
        for term in rawTerms {
            let trimmed = term.trimmingCharacters(in: .whitespacesAndNewlines)
            if trimmed.count < 2 || trimmed.count > 32 { continue }
            let key = trimmed.lowercased()
            if seen.contains(key) { continue }
            seen.insert(key)
            cleaned.append(trimmed)
            if cleaned.count >= 60 { break }
        }
        DispatchQueue.main.async {
            self.dynamicContextualTerms = cleaned
        }
    }

    private func mergedContextualStrings() -> [String] {
        var seen = Set<String>()
        var out: [String] = []
        for term in VoiceEngine.contextualTerms + dynamicContextualTerms {
            let key = term.lowercased()
            if seen.contains(key) { continue }
            seen.insert(key)
            out.append(term)
            if out.count >= 80 { break }
        }
        return out
    }

    private func beginCapture() {
        stopListeningInternal(clearTranscript: true, clearHold: false)
        guard let recognizer = speechRecognizer, recognizer.isAvailable else {
            phase = .error
            statusText = "Indisponível"
            errorMessage = "Reconhecimento de fala indisponível neste aparelho."
            triggerHaptic(.error)
            return
        }

        do {
            try configureAudioSessionForVoice(preferSpeaker: false)
        } catch {
            phase = .error
            statusText = "Erro de áudio"
            errorMessage = "Não foi possível iniciar o microfone."
            triggerHaptic(.error)
            return
        }

        let request = SFSpeechAudioBufferRecognitionRequest()
        request.shouldReportPartialResults = true
        if #available(iOS 13, *) {
            // Usa o reconhecedor Siri completo da Apple (grátis) em vez do modelo offline reduzido,
            // que tem baixa precisão para pt-BR e termos técnicos de rede.
            request.requiresOnDeviceRecognition = false
        }
        request.contextualStrings = mergedContextualStrings()
        if #available(iOS 16, *) {
            request.addsPunctuation = true
        }
        self.recognitionRequest = request

        let inputNode = audioEngine.inputNode
        let format = inputNode.outputFormat(forBus: 0)
        guard format.sampleRate > 0, format.channelCount > 0 else {
            phase = .error
            statusText = "Microfone indisponível"
            errorMessage = "Nenhuma entrada de áudio ativa encontrada."
            triggerHaptic(.error)
            return
        }

        if useCloudStt && !isListeningForApproval {
            startCloudClipRecording(format: format)
        }

        inputNode.installTap(onBus: 0, bufferSize: 1024, format: format) { [weak self] buffer, _ in
            guard let self = self else { return }
            request.append(buffer)
            self.writeCloudBuffer(buffer)
            let bands = VoiceEngine.computeFrequencyBands(from: buffer)
            let level = bands.energy
            DispatchQueue.main.async {
                // Suaviza subidas e quedas para deixar o orb orgânico.
                let alpha = level > self.audioLevel ? 0.35 : 0.14
                self.audioLevel = self.audioLevel * (1.0 - alpha) + level * alpha
                self.bassLevel = self.bassLevel * (1.0 - alpha) + bands.bass * alpha
                self.midLevel = self.midLevel * (1.0 - alpha) + bands.mid * alpha
                self.trebleLevel = self.trebleLevel * (1.0 - alpha) + bands.treble * alpha
                if level < 0.18 {
                    self.noiseFloor = self.noiseFloor * 0.94 + level * 0.06
                }
                let speechGate = max(0.20, self.noiseFloor * 2.5)
                if level > speechGate {
                    self.hasHeardSpeech = true
                    self.lastVoiceAt = Date()
                }
            }
        }
        isTapInstalled = true

        audioEngine.prepare()
        do {
            try audioEngine.start()
        } catch {
            stopListeningInternal(clearTranscript: false)
            phase = .error
            statusText = "Erro de áudio"
            errorMessage = "Não foi possível iniciar a captura de voz."
            triggerHaptic(.error)
            return
        }

        hasHeardSpeech = false
        finalizing = false
        noiseFloor = 0.03
        committedTranscript = ""
        lastTranscriptText = ""
        let now = Date()
        captureStartedAt = now
        lastVoiceAt = now
        lastTranscriptChangeAt = now
        if isListeningForApproval {
            phase = .approval
            if taskStartedAt == nil { taskStartedAt = Date() }
            statusText = approval?.critical == true ? "Diga \"confirmo\" ou \"cancelar\"" : "Diga \"aprovar\" ou \"cancelar\""
        } else {
            phase = .listening
            taskStartedAt = nil
            statusText = isHoldToTalk ? "Segurando — solte para enviar" : "Ouvindo..."
        }
        spokenCaption = ""
        triggerHaptic(.light)

        silenceTimer?.invalidate()
        silenceTimer = Timer.scheduledTimer(withTimeInterval: 0.15, repeats: true) { [weak self] _ in
            self?.checkSilenceEndpoint()
        }

        recognitionTask = recognizer.recognitionTask(with: request) { [weak self] result, error in
            guard let self = self else { return }
            DispatchQueue.main.async {
                if let result = result {
                    let raw = result.bestTranscription.formattedString.trimmingCharacters(in: .whitespacesAndNewlines)
                    if !raw.isEmpty {
                        // Se o reconhecedor reiniciou o segmento após pausa curta, preserva o texto já capturado.
                        if !self.lastTranscriptText.isEmpty {
                            let prevWords = self.lastTranscriptText.split(separator: " ")
                            let prevPrefix = String(self.lastTranscriptText.prefix(6)).lowercased()
                            let rawPrefix = String(raw.prefix(6)).lowercased()
                            if prevWords.count >= 2 && raw.count + 4 < self.lastTranscriptText.count && prevPrefix != rawPrefix {
                                self.committedTranscript = self.committedTranscript.isEmpty
                                    ? self.lastTranscriptText
                                    : "\(self.committedTranscript) \(self.lastTranscriptText)"
                            }
                        }
                        self.lastTranscriptText = raw
                        let combined = self.committedTranscript.isEmpty
                            ? raw
                            : "\(self.committedTranscript) \(raw)"
                        if combined != self.transcript {
                            self.transcript = combined
                            self.hasHeardSpeech = true
                            let changeNow = Date()
                            self.lastTranscriptChangeAt = changeNow
                            self.lastVoiceAt = changeNow
                        }
                    }
                    if result.isFinal {
                        let lastActivity = max(self.lastVoiceAt, self.lastTranscriptChangeAt)
                        if Date().timeIntervalSince(lastActivity) >= 0.6 {
                            self.finalizeListeningAndSend()
                        }
                        return
                    }
                }
                if let error = error {
                    // Ignora cancelamentos intencionais após envio ou troca de fase.
                    if self.finalizing || (self.phase != .listening && !self.isListeningForApproval) { return }
                    let text = self.transcript.trimmingCharacters(in: .whitespacesAndNewlines)
                    if !text.isEmpty {
                        self.finalizeListeningAndSend()
                    } else {
                        self.stopListeningInternal(clearTranscript: false)
                        let ns = error as NSError
                        // Código 216 / 1110 são cancelamento/sem fala no Speech framework.
                        if ns.code == 216 || ns.code == 1110 {
                            self.phase = .idle
                            self.statusText = "Toque para falar"
                        } else {
                            self.phase = .error
                            self.statusText = "Não entendi"
                            self.errorMessage = "Tente falar novamente."
                        }
                    }
                }
            }
        }
    }

    private func checkSilenceEndpoint() {
        guard (phase == .listening || isListeningForApproval), !finalizing else { return }
        let now = Date()
        let elapsed = now.timeIntervalSince(captureStartedAt)
        // Teto de segurança (evita estourar 4 MB no STT na nuvem).
        if elapsed >= VoiceEngine.maxRecordDuration {
            finalizeListeningAndSend()
            return
        }
        // Em hold-to-talk (Push-to-Talk), quem decide enviar é soltar o dedo.
        if isHoldToTalk { return }
        let trimmed = transcript.trimmingCharacters(in: .whitespacesAndNewlines)
        if !hasHeardSpeech && trimmed.isEmpty {
            if elapsed >= VoiceEngine.startupSilenceTimeout {
                if isListeningForApproval {
                    listenForApprovalAgain(saying: nil)
                    return
                }
                stopListeningInternal(clearTranscript: true)
                phase = .idle
                statusText = "Toque para falar"
            }
            return
        }
        guard !trimmed.isEmpty else { return }
        let lastActivity = max(lastVoiceAt, lastTranscriptChangeAt)
        if now.timeIntervalSince(lastActivity) >= VoiceEngine.silenceTimeout {
            finalizeListeningAndSend()
        }
    }

    /// Inicia captura em modo segurar-para-falar (ideal para ambientes barulhentos / NOC).
    func beginHoldToTalk() {
        DispatchQueue.main.async {
            if self.phase == .listening {
                self.isHoldToTalk = true
                self.statusText = "Segurando — solte para enviar"
                self.triggerHaptic(.medium)
            } else {
                self.isHoldToTalk = true
                self.startListening()
            }
        }
    }

    /// Solta o botão no modo segurar-para-falar: envia imediatamente o que foi capturado.
    func endHoldToTalk() {
        DispatchQueue.main.async {
            guard self.isHoldToTalk else { return }
            self.isHoldToTalk = false
            let hasText = !self.transcript.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            if self.phase == .listening && (hasText || self.useCloudStt) {
                self.finalizeListeningAndSend()
            } else if self.phase == .listening {
                self.stopListeningInternal(clearTranscript: true)
                self.phase = .idle
                self.statusText = "Toque para falar"
            }
        }
    }

    /// Envia imediatamente o que foi transcrito até agora (botão "Enviar agora").
    func commitListeningNow() {
        DispatchQueue.main.async {
            if self.phase == .listening {
                self.finalizeListeningAndSend()
            }
        }
    }

    func stopListening(clearTranscript: Bool = false) {
        DispatchQueue.main.async {
            self.stopListeningInternal(clearTranscript: clearTranscript)
            if self.phase == .listening {
                self.phase = .idle
                self.statusText = "Toque para falar"
            }
        }
    }

    private func finalizeListeningAndSend() {
        if finalizing { return }
        finalizing = true
        let wasApprovalListen = isListeningForApproval
        isListeningForApproval = false
        let rawText = transcript.trimmingCharacters(in: .whitespacesAndNewlines)
        let text = VoiceEngine.normalizeNetworkTerms(rawText)
        let recordedData = stopCloudClipRecording()
        stopListeningInternal(clearTranscript: false)
        finalizing = false
        if wasApprovalListen && approval != nil && text.isEmpty {
            listenForApprovalAgain(saying: nil)
            return
        }
        guard !text.isEmpty || recordedData != nil else {
            phase = .idle
            statusText = "Toque para falar"
            return
        }
        transcript = text
        if wasApprovalListen {
            let critical = approval?.critical ?? false
            if let decision = VoiceConsent.decide(text, critical: critical) {
                respondApproval(decision)
                return
            }
            if approval != nil {
                listenForApprovalAgain(
                    saying: critical ? "Diga confirmo ou cancelar." : "Não entendi. Diga aprovar ou cancelar."
                )
                return
            }
        }
        phase = .thinking
        if taskStartedAt == nil { taskStartedAt = Date() }
        statusText = "Pensando..."
        errorMessage = nil
        triggerHaptic(.medium)
        if useCloudStt, let data = recordedData {
            onFinalAudio?(data.base64EncodedString(), "wav", text)
        } else {
            onFinalTranscript?(text)
        }
    }

    /// Grava o mesmo stream PCM do `AVAudioEngine` em um WAV 16-bit mono
    /// (zero conflito com um segundo `AVAudioRecorder`).
    private func startCloudClipRecording(format: AVAudioFormat) {
        stopCloudClipRecording()
        let url = FileManager.default.temporaryDirectory
            .appendingPathComponent("zerith-voice-\(UUID().uuidString).wav")
        let wavSettings: [String: Any] = [
            AVFormatIDKey: Int(kAudioFormatLinearPCM),
            AVSampleRateKey: format.sampleRate,
            AVNumberOfChannelsKey: 1,
            AVLinearPCMBitDepthKey: 16,
            AVLinearPCMIsFloatKey: false,
            AVLinearPCMIsBigEndianKey: false,
        ]
        if let file = try? AVAudioFile(
            forWriting: url,
            settings: wavSettings,
            commonFormat: format.commonFormat,
            interleaved: format.isInterleaved
        ) {
            recordFileLock.lock()
            recordingFile = file
            recordedAudioURL = url
            recordFileLock.unlock()
        }
    }

    private func writeCloudBuffer(_ buffer: AVAudioPCMBuffer) {
        recordFileLock.lock()
        let file = recordingFile
        recordFileLock.unlock()
        if let file = file {
            try? file.write(from: buffer)
        }
    }

    @discardableResult
    private func stopCloudClipRecording() -> Data? {
        recordFileLock.lock()
        recordingFile = nil
        let url = recordedAudioURL
        recordedAudioURL = nil
        recordFileLock.unlock()
        guard let url = url else { return nil }
        defer { try? FileManager.default.removeItem(at: url) }
        return try? Data(contentsOf: url)
    }

    /// Corrige erros fonéticos comuns do reconhecedor `pt-BR` para termos de ISP/redes.
    static func normalizeNetworkTerms(_ raw: String) -> String {
        var out = raw
        let replacements: [(String, String)] = [
            (#"\b(olte|olti|ó éle tê|o l t)\b"#, "OLT"),
            (#"\b(onte|ó éne tê|o n t)\b"#, "ONT"),
            (#"\bontem(?=\s+(dispon[ií]vel|livre|nova|autoriz|gravar|cliente|parks|huawei|zte|fiberhome))\b"#, "ONT"),
            (#"\b(gep[ãa]o|g\s*pom|g[êe]\s*pom|gpon)\b"#, "GPON"),
            (#"\b(vil[ãa]|velan|v[êe]\s*lan|vlan)\b"#, "VLAN"),
            (#"\b(p[êe]\s*p[êe]\s*p[êe]\s*o\s*[êe]|ppp\s*oe|pppoe)\b"#, "PPPoE"),
            (#"\b(micro\s*tique|mikrotik)\b"#, "MikroTik"),
            (#"\b(faiber\s*home|fiber\s*home|fiberhome)\b"#, "Fiberhome"),
            (#"\b(uau\s*ei|huawei)\b"#, "Huawei"),
            (#"\b(z[êe]\s*t[êe]\s*[ée]|zte)\b"#, "ZTE"),
            (#"\b(b[êe]\s*g[êe]\s*p[êe]|bgp)\b"#, "BGP"),
            (#"\bospf\b"#, "OSPF"),
            (#"\bcgnat\b"#, "CGNAT"),
            (#"\bsnmp\b"#, "SNMP"),
            (#"\bzabbix\b"#, "Zabbix"),
            (#"\bproxmox\b"#, "Proxmox"),
        ]
        for (pattern, target) in replacements {
            if let regex = try? NSRegularExpression(pattern: pattern, options: [.caseInsensitive]) {
                let range = NSRange(out.startIndex..<out.endIndex, in: out)
                out = regex.stringByReplacingMatches(in: out, options: [], range: range, withTemplate: target)
            }
        }
        let hasNetworkContext = out.range(
            of: #"\b(olt|ont|gpon|gravar|provision|autoriz|cliente)\b"#,
            options: [.regularExpression, .caseInsensitive]
        ) != nil
        if hasNetworkContext, let parksRegex = try? NSRegularExpression(pattern: #"\bparques\b"#, options: [.caseInsensitive]) {
            let range = NSRange(out.startIndex..<out.endIndex, in: out)
            out = parksRegex.stringByReplacingMatches(in: out, options: [], range: range, withTemplate: "Parks")
        }
        return out
    }

    /// The task is stopped until there is an answer: listens a few more times
    /// before leaving it to the button.
    private func listenForApprovalAgain(saying text: String?) {
        stopListeningInternal(clearTranscript: true)
        isListeningForApproval = false
        phase = .approval
        guard approvalRetries < VoiceEngine.maxApprovalRetries else {
            statusText = "Aguardando sua aprovação"
            return
        }
        approvalRetries += 1
        if let text = text, !isMuted {
            pendingVoiceApprovalListen = true
            enqueueSpeech(text)
        } else {
            isListeningForApproval = true
            beginCapture()
        }
    }

    /// Speech is about to start: an approval being listened for is taken up after it.
    private func pauseListeningToSpeak() {
        if isListeningForApproval {
            isListeningForApproval = false
            pendingVoiceApprovalListen = true
        }
        stopListeningInternal(clearTranscript: false)
        if !isLiveModeActive {
            // The Live session already owns the audio; changing it would stop the microphone.
            try? configureAudioSessionForVoice(preferSpeaker: true)
        }
    }

    private func stopListeningInternal(clearTranscript: Bool, clearHold: Bool = true) {
        silenceTimer?.invalidate()
        silenceTimer = nil
        if clearHold {
            isHoldToTalk = false
        }
        _ = stopCloudClipRecording()
        if audioEngine.isRunning {
            audioEngine.stop()
        }
        if isTapInstalled {
            audioEngine.inputNode.removeTap(onBus: 0)
            isTapInstalled = false
        }
        audioEngine.reset()
        recognitionRequest?.endAudio()
        recognitionRequest = nil
        recognitionTask?.cancel()
        recognitionTask = nil
        audioLevel = 0
        bassLevel = 0
        midLevel = 0
        trebleLevel = 0
        if clearTranscript {
            transcript = ""
        }
    }

    // MARK: - TTS (fila de frases)

    func enqueueSpeech(_ raw: String) {
        DispatchQueue.main.async {
            guard !self.isMuted else {
                self.spokenCaption = raw
                return
            }
            let cleaned = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !cleaned.isEmpty else { return }
            if self.isLiveModeActive && self.liveClient.isInterrupted {
                self.speechAfterCall.append(cleaned)
                return
            }
            self.spokenCaption = cleaned
            self.speechQueue.append(cleaned)
            self.pumpSpeechQueue()
        }
    }

    /// Reproduz áudio natural (MP3 base64 retornado pela OpenRouter) em fila contínua.
    func enqueueAudioBase64(_ base64: String, caption: String?) {
        DispatchQueue.main.async {
            if let caption = caption, !caption.isEmpty {
                self.spokenCaption = caption
            }
            guard !self.isMuted else {
                self.notifySpeechQueueEmptyIfIdle()
                return
            }
            guard let data = Data(base64Encoded: base64), !data.isEmpty else {
                return
            }
            self.audioQueue.append(data)
            self.pumpAudioQueue()
        }
    }

    private func pumpAudioQueue() {
        guard !isPlayingAudio, !isSynthesizing, !audioQueue.isEmpty else { return }
        pauseListeningToSpeak()

        let data = audioQueue.removeFirst()
        do {
            let player = try AVAudioPlayer(data: data)
            player.delegate = self
            player.prepareToPlay()
            player.play()
            audioPlayer = player
            isPlayingAudio = true
            phase = .speaking
            statusText = "Respondendo..."
            startSpeakWave()
        } catch {
            isPlayingAudio = false
            audioPlayer = nil
            pumpAudioQueue()
        }
    }

    private func notifySpeechQueueEmptyIfIdle() {
        guard speechQueue.isEmpty, audioQueue.isEmpty, !isPlayingAudio, !isSynthesizing else { return }
        speakWaveTimer?.invalidate()
        speakWaveTimer = nil
        audioLevel = 0
        bassLevel = 0
        midLevel = 0
        trebleLevel = 0
        if pendingVoiceApprovalListen, let req = approval, req.allowVoiceConfirm {
            pendingVoiceApprovalListen = false
            isListeningForApproval = true
            beginCapture()
            return
        }
        if isLiveModeActive {
            // Spoken with the session closed: open it, so the user can answer.
            if isLiveStandby {
                liveClient.wakeUp()
            } else if phase == .speaking {
                phase = approval == nil ? .listening : .approval
                statusText = approval == nil ? "Live · Ouvindo..." : "Confirmação necessária"
            }
            return
        }
        if phase == .speaking {
            phase = .idle
            taskStartedAt = nil
            statusText = "Toque para falar"
        }
        onSpeechDone?()
        if continuousMode && isOverlayExpanded && approval == nil {
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.45) { [weak self] in
                guard let self = self,
                      self.continuousMode,
                      self.isOverlayExpanded,
                      self.approval == nil,
                      self.phase == .idle else { return }
                self.beginCapture()
            }
        }
    }

    func cancelSpeech() {
        DispatchQueue.main.async {
            self.cancelSpeechInternal()
            if self.phase == .speaking {
                self.phase = .idle
                self.statusText = "Toque para falar"
            }
        }
    }

    func interrupt() {
        DispatchQueue.main.async {
            if self.isLiveModeActive {
                self.stopGeminiLive()
            }
            self.cancelSpeechInternal()
            self.stopListeningInternal(clearTranscript: false)
            self.approval = nil
            self.phase = .idle
            self.taskStartedAt = nil
            self.statusText = "Toque para falar"
            self.triggerHaptic(.light)
            self.onInterrupt?()
        }
    }

    private func cancelSpeechInternal() {
        liveSpeechWatchdog?.cancel()
        liveSpeechWatchdog = nil
        clearPendingLiveCue()
        speechQueue.removeAll()
        audioQueue.removeAll()
        isSynthesizing = false
        isPlayingAudio = false
        pendingVoiceApprovalListen = false
        isListeningForApproval = false
        audioPlayer?.stop()
        audioPlayer = nil
        speakWaveTimer?.invalidate()
        speakWaveTimer = nil
        audioLevel = 0
        bassLevel = 0
        midLevel = 0
        trebleLevel = 0
        if synthesizer.isSpeaking || synthesizer.isPaused {
            synthesizer.stopSpeaking(at: .immediate)
        }
    }

    private func pumpSpeechQueue() {
        guard !isSynthesizing, !speechQueue.isEmpty else { return }
        pauseListeningToSpeak()

        let sentence = speechQueue.removeFirst()
        let utterance = AVSpeechUtterance(string: sentence)
        utterance.voice = VoiceEngine.preferredPortugueseVoice()
        utterance.rate = 0.52
        utterance.pitchMultiplier = 1.0
        utterance.preUtteranceDelay = 0.02
        utterance.postUtteranceDelay = 0.05

        isSynthesizing = true
        phase = .speaking
        statusText = "Respondendo..."
        startSpeakWave()
        synthesizer.speak(utterance)
    }

    private func startSpeakWave() {
        speakWaveTimer?.invalidate()
        speakWaveTimer = Timer.scheduledTimer(withTimeInterval: 0.05, repeats: true) { [weak self] _ in
            guard let self = self, self.phase == .speaking else { return }
            self.speakWavePhase += 0.24
            let p = self.speakWavePhase
            let bass = 0.32 + 0.38 * abs(sin(p * 0.85))
            let mid = 0.28 + 0.42 * abs(sin(p * 1.45 + 0.9))
            let treble = 0.20 + 0.36 * abs(sin(p * 2.35 + 1.7))
            self.bassLevel = max(0.06, min(0.95, bass))
            self.midLevel = max(0.06, min(0.95, mid))
            self.trebleLevel = max(0.05, min(0.90, treble))
            self.audioLevel = max(0.08, min(0.95, 0.35 * bass + 0.45 * mid + 0.20 * treble))
        }
    }

    private static func preferredPortugueseVoice() -> AVSpeechSynthesisVoice? {
        let ptVoices = AVSpeechSynthesisVoice.speechVoices().filter {
            $0.language.lowercased().hasPrefix("pt-br")
        }
        if let premium = ptVoices.first(where: { $0.quality == .premium }) {
            return premium
        }
        if let enhanced = ptVoices.first(where: { $0.quality == .enhanced }) {
            return enhanced
        }
        return AVSpeechSynthesisVoice(language: "pt-BR") ?? AVSpeechSynthesisVoice.speechVoices().first
    }

    // MARK: - Estado vindo do JS

    func applyRemoteState(phase: VoicePhase, status: String?, caption: String?, error: String?) {
        DispatchQueue.main.async {
            if phase == .idle || phase == .error {
                self.clearPendingLiveCue()
            }
            if phase != .speaking && self.isSynthesizing && (phase == .thinking || phase == .acting) {
                // Não interrompe a frase que já está falando.
                if let status = status { self.statusText = status }
                return
            }
            if self.phase == .listening && !self.isLiveModeActive && (phase == .thinking || phase == .acting) {
                // The user is adding something to the running task: its steps
                // must not close the microphone.
                return
            }
            if phase != .approval {
                self.approval = nil
            }
            self.phase = phase
            switch phase {
            case .thinking, .acting, .approval:
                if self.taskStartedAt == nil { self.taskStartedAt = Date() }
            case .idle, .listening, .error:
                self.taskStartedAt = nil
            case .speaking:
                break
            }
            if let status = status, !status.isEmpty {
                self.statusText = status
            } else {
                switch phase {
                case .idle: self.statusText = "Toque para falar"
                case .listening: self.statusText = "Ouvindo..."
                case .thinking: self.statusText = "Pensando..."
                case .acting: self.statusText = "Executando..."
                case .speaking: self.statusText = "Respondendo..."
                case .approval: self.statusText = "Confirmação necessária"
                case .error: self.statusText = "Algo deu errado"
                }
            }
            if let caption = caption {
                self.spokenCaption = caption
            }
            self.errorMessage = error
        }
    }

    func applyApproval(_ req: VoiceApprovalRequest?) {
        DispatchQueue.main.async {
            self.approval = req
            if let req = req {
                self.approvalShownAt = Date()
                self.approvalRetries = 0
                let voiceConfirmAllowed = req.allowVoiceConfirm && !self.isLiveModeActive
                self.phase = .approval
                self.statusText = req.allowVoiceConfirm
                    ? (req.critical ? "Ação crítica — diga \"confirmo\"" : "Confirme (toque ou diga \"aprovar\")")
                    : "Confirme no botão"
                self.pendingVoiceApprovalListen = voiceConfirmAllowed
                self.triggerHaptic(.warning)
                if self.isLiveModeActive {
                    // Frase determinística vinda do narrador (sem alvo cru/segredo):
                    // o Live só lê o texto fixo, sem inventar status de aprovação.
                    let speechText = req.speech.trimmingCharacters(in: .whitespacesAndNewlines)
                    let cleanSpeech = speechText.isEmpty
                        ? (req.allowVoiceConfirm
                            ? "Preciso da sua aprovação. Diga aprovar ou cancelar."
                            : "Preciso que você aprove na tela.")
                        : speechText.replacingOccurrences(of: "\"", with: "")
                    let cue = "[STATUS FIXO #approval-\(req.approvalId) — leia exatamente o texto abaixo, uma única vez, sem acrescentar, resumir ou repetir: \"\(cleanSpeech)\"]"
                    let fallback = cleanSpeech
                    let targetId = req.approvalId
                    // Wait until the model finishes its current sentence before
                    // injecting the cue (clientContent interrupts generation).
                    if !self.liveClient.isConnected {
                        self.enqueueSpeech(fallback)
                        return
                    }
                    self.sendLiveCueWhenIdle(cue) { [weak self] in
                        guard let self = self, self.isLiveModeActive, !self.isMuted,
                              self.approval?.approvalId == targetId else { return }
                        // Se o Gemini Live não anunciar a aprovação em ~1,6s, fala
                        // localmente — o usuário não pode ficar sem saber que o
                        // turno está parado esperando a decisão dele.
                        let baseline = self.liveClient.playbackChunkCount()
                        let work = DispatchWorkItem { [weak self] in
                            guard let self = self, self.isLiveModeActive, !self.isMuted,
                                  self.approval?.approvalId == targetId,
                                  self.liveClient.playbackChunkCount() == baseline,
                                  !self.isPlayingAudio, !self.isSynthesizing else { return }
                            self.liveClient.suppressPlayback(for: 6.0)
                            self.enqueueSpeech(fallback)
                        }
                        self.liveSpeechWatchdog?.cancel()
                        self.liveSpeechWatchdog = work
                        DispatchQueue.main.asyncAfter(deadline: .now() + 1.6, execute: work)
                    }
                }
                if voiceConfirmAllowed {
                    let targetId = req.approvalId
                    DispatchQueue.main.asyncAfter(deadline: .now() + 0.35) { [weak self] in
                        guard let self = self,
                              self.pendingVoiceApprovalListen,
                              self.approval?.approvalId == targetId,
                              !self.isPlayingAudio,
                              !self.isSynthesizing,
                              self.speechQueue.isEmpty,
                              self.audioQueue.isEmpty else { return }
                        self.pendingVoiceApprovalListen = false
                        self.isListeningForApproval = true
                        self.beginCapture()
                    }
                }
            } else {
                self.pendingVoiceApprovalListen = false
                self.isListeningForApproval = false
                self.liveSpeechWatchdog?.cancel()
                self.liveSpeechWatchdog = nil
            }
        }
    }

    func respondApproval(_ decision: String) {
        guard let current = approval else { return }
        approval = nil
        liveSpeechWatchdog?.cancel()
        liveSpeechWatchdog = nil
        phase = .thinking
        if taskStartedAt == nil { taskStartedAt = Date() }
        statusText = decision == "approve" ? "Aprovado - executando..." : "Cancelado..."
        if decision == "approve" {
            triggerHaptic(.success)
        } else {
            triggerHaptic(.light)
        }
        onApprovalDecision?(current.turnId, current.approvalId, decision)
    }

    func toggleMute() {
        isMuted.toggle()
        liveClient.isMuted = isMuted
        if isMuted {
            cancelSpeechInternal()
        }
        let gen = UISelectionFeedbackGenerator()
        gen.prepare()
        gen.selectionChanged()
    }

    func toggleContinuousMode() {
        continuousMode.toggle()
        let gen = UISelectionFeedbackGenerator()
        gen.prepare()
        gen.selectionChanged()
        onContinuousModeChanged?(continuousMode)
    }

    func cycleOrbStyle() {
        let next: String
        switch orbStyle {
        case "fluid": next = "constellation"
        case "constellation": next = "cubes"
        default: next = "fluid"
        }
        orbStyle = next
        let gen = UISelectionFeedbackGenerator()
        gen.prepare()
        gen.selectionChanged()
        onOrbStyleChanged?(next)
    }

    func resetAll() {
        DispatchQueue.main.async {
            self.liveClient.disconnect()
            self.isLiveModeActive = false
            UIApplication.shared.isIdleTimerDisabled = false
            self.stopListeningInternal(clearTranscript: true)
            self.cancelSpeechInternal()
            self.approval = nil
            self.spokenCaption = ""
            self.errorMessage = nil
            self.phase = .idle
            self.taskStartedAt = nil
            self.statusText = "Toque para falar"
        }
    }

    private func triggerHaptic(_ style: UINotificationFeedbackGenerator.FeedbackType) {
        let gen = UINotificationFeedbackGenerator()
        gen.prepare()
        gen.notificationOccurred(style)
    }

    private func triggerHaptic(_ style: UIImpactFeedbackGenerator.FeedbackStyle) {
        let gen = UIImpactFeedbackGenerator(style: style)
        gen.prepare()
        gen.impactOccurred()
    }

    /// Calcula energia total + 3 bandas aproximadas (graves/médios/agudos) usando `vDSP`,
    /// seguro para qualquer tamanho de buffer sem exigir potência de 2.
    static func computeFrequencyBands(
        from buffer: AVAudioPCMBuffer
    ) -> (energy: Double, bass: Double, mid: Double, treble: Double) {
        guard let channelData = buffer.floatChannelData?[0] else {
            return (0, 0, 0, 0)
        }
        let frameCount = Int(buffer.frameLength)
        guard frameCount > 4 else { return (0, 0, 0, 0) }

        let count = vDSP_Length(frameCount)
        var overallRms: Float = 0
        vDSP_rmsqv(channelData, 1, &overallRms, count)

        // Primeira derivada (sensível a médios/agudos) e segunda derivada (sensível a agudos).
        var diffSum: Float = 0
        var accelSum: Float = 0
        for i in 1..<frameCount {
            let d1 = channelData[i] - channelData[i - 1]
            diffSum += d1 * d1
            if i >= 2 {
                let d2 = channelData[i] - 2 * channelData[i - 1] + channelData[i - 2]
                accelSum += d2 * d2
            }
        }
        let diffRms = sqrt(diffSum / Float(max(1, frameCount - 1)))
        let accelRms = sqrt(accelSum / Float(max(1, frameCount - 2)))

        let energy = max(0, min(1, Double((overallRms - 0.004) / 0.16)))
        let treble = max(0, min(1, Double((accelRms - 0.002) / 0.08)))
        let mid = max(0, min(1, Double((diffRms - 0.003) / 0.11)))
        let bass = max(0, min(1, energy * 1.15 - treble * 0.25))
        return (energy, bass, mid, treble)
    }
}

extension VoiceEngine: AVSpeechSynthesizerDelegate, AVAudioPlayerDelegate {
    func speechSynthesizer(_ synthesizer: AVSpeechSynthesizer, didFinish utterance: AVSpeechUtterance) {
        DispatchQueue.main.async {
            self.isSynthesizing = false
            if !self.speechQueue.isEmpty {
                self.pumpSpeechQueue()
            } else if !self.audioQueue.isEmpty {
                self.pumpAudioQueue()
            } else {
                self.notifySpeechQueueEmptyIfIdle()
            }
        }
    }

    func speechSynthesizer(_ synthesizer: AVSpeechSynthesizer, didCancel utterance: AVSpeechUtterance) {
        DispatchQueue.main.async {
            self.isSynthesizing = false
        }
    }

    func audioPlayerDidFinishPlaying(_ player: AVAudioPlayer, successfully flag: Bool) {
        DispatchQueue.main.async {
            self.isPlayingAudio = false
            self.audioPlayer = nil
            if !self.audioQueue.isEmpty {
                self.pumpAudioQueue()
            } else if !self.speechQueue.isEmpty {
                self.pumpSpeechQueue()
            } else {
                self.notifySpeechQueueEmptyIfIdle()
            }
        }
    }
}
