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
}

/// Motor nativo de voz do Zerith iOS:
/// - STT em tempo real (`AVAudioEngine` + `SFSpeechRecognizer`, `pt-BR`, reconhecedor Siri na nuvem);
/// - Nível de áudio suavizado (RMS 0...1) para animar o orb em 60/120 fps;
/// - VAD simples de silêncio (~1,65 s após fala) para envio automático;
/// - TTS em fila de frases (`AVSpeechSynthesizer` / `AVAudioPlayer`) com roteamento consistente no alto-falante.
final class VoiceEngine: NSObject, ObservableObject {
    @Published var phase: VoicePhase = .idle
    @Published var statusText: String = "Toque para falar"
    @Published var transcript: String = ""
    @Published var spokenCaption: String = ""
    @Published var errorMessage: String?
    @Published var audioLevel: Double = 0
    @Published var bassLevel: Double = 0
    @Published var midLevel: Double = 0
    @Published var trebleLevel: Double = 0
    @Published var isMuted: Bool = false
    @Published var continuousMode: Bool = false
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

    /// Quando `true`, grava também o clip `.m4a` para transcrição via OpenRouter STT.
    var useCloudStt: Bool = false

    private var dynamicContextualTerms: [String] = []

    private let speechRecognizer: SFSpeechRecognizer? =
        SFSpeechRecognizer(locale: Locale(identifier: "pt-BR")) ?? SFSpeechRecognizer()
    private let audioEngine = AVAudioEngine()
    private let synthesizer = AVSpeechSynthesizer()
    private var audioPlayer: AVAudioPlayer?
    private var audioQueue: [Data] = []
    private var isPlayingAudio = false
    private var audioRecorder: AVAudioRecorder?
    private var recordedAudioURL: URL?
    private var isListeningForApproval = false
    private var pendingVoiceApprovalListen = false

    private var recognitionRequest: SFSpeechAudioBufferRecognitionRequest?
    private var recognitionTask: SFSpeechRecognitionTask?
    private var speechQueue: [String] = []
    private var isSynthesizing = false
    private var isTapInstalled = false

    // Controle de VAD (detecção de fim de fala)
    private var hasHeardSpeech = false
    private var lastVoiceAt: Date = Date()
    private var silenceTimer: Timer?
    private var finalizing = false

    // Envelope sintético leve enquanto o TTS fala (para animar o orb)
    private var speakWaveTimer: Timer?
    private var speakWavePhase: Double = 0

    // Configurações de VAD
    private static let speechThreshold: Double = 0.06
    private static let silenceTimeout: TimeInterval = 1.65

    private static let contextualTerms: [String] = [
        "Zerith", "ONT", "OLT", "GPON", "PPPoE", "VLAN",
        "Parks", "Huawei", "ZTE", "Fiberhome", "MikroTik",
        "BGP", "OSPF", "Amauri", "aprovar", "cancelar",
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
        if preferSpeaker {
            try? audioSession.overrideOutputAudioPort(.speaker)
        }
    }

    override init() {
        super.init()
        synthesizer.delegate = self
    }

    deinit {
        stopListeningInternal(clearTranscript: false)
        cancelSpeechInternal()
    }

    // MARK: - Permissões e captura

    func startListening() {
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
        stopListeningInternal(clearTranscript: true)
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

        inputNode.installTap(onBus: 0, bufferSize: 1024, format: format) { [weak self] buffer, _ in
            guard let self = self else { return }
            request.append(buffer)
            let bands = VoiceEngine.computeFrequencyBands(from: buffer)
            let level = bands.energy
            DispatchQueue.main.async {
                // Suaviza subidas e quedas para deixar o orb orgânico.
                let alpha = level > self.audioLevel ? 0.35 : 0.14
                self.audioLevel = self.audioLevel * (1.0 - alpha) + level * alpha
                self.bassLevel = self.bassLevel * (1.0 - alpha) + bands.bass * alpha
                self.midLevel = self.midLevel * (1.0 - alpha) + bands.mid * alpha
                self.trebleLevel = self.trebleLevel * (1.0 - alpha) + bands.treble * alpha
                if level > VoiceEngine.speechThreshold {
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

        if useCloudStt && !isListeningForApproval {
            startCloudClipRecording()
        }

        hasHeardSpeech = false
        finalizing = false
        lastVoiceAt = Date()
        if isListeningForApproval {
            phase = .approval
            statusText = "Diga \"aprovar\" ou \"cancelar\""
        } else {
            phase = .listening
            statusText = "Ouvindo..."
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
                    let text = result.bestTranscription.formattedString
                    if !text.isEmpty {
                        self.transcript = text
                        self.hasHeardSpeech = true
                        self.lastVoiceAt = Date()
                    }
                    if result.isFinal {
                        self.finalizeListeningAndSend()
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
        guard (phase == .listening || isListeningForApproval), !finalizing, hasHeardSpeech else { return }
        let trimmed = transcript.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }
        if Date().timeIntervalSince(lastVoiceAt) >= VoiceEngine.silenceTimeout {
            finalizeListeningAndSend()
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
        let text = transcript.trimmingCharacters(in: .whitespacesAndNewlines)
        let recordedData = stopCloudClipRecording()
        stopListeningInternal(clearTranscript: false)
        finalizing = false
        guard !text.isEmpty || recordedData != nil else {
            phase = .idle
            statusText = "Toque para falar"
            return
        }
        if wasApprovalListen {
            if let decision = VoiceEngine.parseVoiceApproval(text) {
                respondApproval(decision)
                return
            }
            if approval != nil {
                phase = .approval
                statusText = "Não entendi — toque ou diga \"aprovar\" / \"cancelar\""
                return
            }
        }
        phase = .thinking
        statusText = "Pensando..."
        errorMessage = nil
        triggerHaptic(.medium)
        if useCloudStt, let data = recordedData {
            onFinalAudio?(data.base64EncodedString(), "m4a", text)
        } else {
            onFinalTranscript?(text)
        }
    }

    private func startCloudClipRecording() {
        stopCloudClipRecording()
        let url = FileManager.default.temporaryDirectory
            .appendingPathComponent("zerith-voice-\(UUID().uuidString).m4a")
        let settings: [String: Any] = [
            AVFormatIDKey: Int(kAudioFormatMPEG4AAC),
            AVSampleRateKey: 16000,
            AVNumberOfChannelsKey: 1,
            AVEncoderAudioQualityKey: AVAudioQuality.medium.rawValue,
        ]
        if let recorder = try? AVAudioRecorder(url: url, settings: settings) {
            recorder.record()
            audioRecorder = recorder
            recordedAudioURL = url
        }
    }

    @discardableResult
    private func stopCloudClipRecording() -> Data? {
        audioRecorder?.stop()
        audioRecorder = nil
        guard let url = recordedAudioURL else { return nil }
        recordedAudioURL = nil
        defer { try? FileManager.default.removeItem(at: url) }
        return try? Data(contentsOf: url)
    }

    private static func parseVoiceApproval(_ raw: String) -> String? {
        let low = raw
            .folding(options: [.diacriticInsensitive, .caseInsensitive], locale: Locale(identifier: "pt_BR"))
            .trimmingCharacters(in: CharacterSet.alphanumerics.inverted)
        let denyPhrases = ["nao aprovar", "cancelar", "negar", "abortar", "parar", "recusar", "nao"]
        for p in denyPhrases {
            if low == p || low.hasPrefix(p + " ") || low.hasSuffix(" " + p) {
                return "deny"
            }
        }
        let allowPhrases = ["sim aprovar", "pode aprovar", "aprovar", "pode gravar", "sim gravar", "confirmar", "sim confirmar", "pode executar", "pode fazer"]
        for p in allowPhrases {
            if low == p || low.contains(p) {
                return "approve"
            }
        }
        return nil
    }

    private func stopListeningInternal(clearTranscript: Bool) {
        silenceTimer?.invalidate()
        silenceTimer = nil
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
        stopListeningInternal(clearTranscript: false)
        try? configureAudioSessionForVoice(preferSpeaker: true)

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
        if phase == .speaking {
            phase = .idle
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
            self.cancelSpeechInternal()
            self.stopListeningInternal(clearTranscript: false)
            self.approval = nil
            self.phase = .idle
            self.statusText = "Toque para falar"
            self.triggerHaptic(.light)
            self.onInterrupt?()
        }
    }

    private func cancelSpeechInternal() {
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
        stopListeningInternal(clearTranscript: false)
        try? configureAudioSessionForVoice(preferSpeaker: true)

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
            if phase != .speaking && self.isSynthesizing && (phase == .thinking || phase == .acting) {
                // Não interrompe a frase que já está falando.
                if let status = status { self.statusText = status }
                return
            }
            if phase != .approval {
                self.approval = nil
            }
            self.phase = phase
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
                self.phase = .approval
                self.statusText = req.allowVoiceConfirm
                    ? "Confirme (toque ou diga \"aprovar\")"
                    : "Ação crítica — confirme no botão"
                self.pendingVoiceApprovalListen = req.allowVoiceConfirm
                self.triggerHaptic(.warning)
                if req.allowVoiceConfirm {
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
            }
        }
    }

    func respondApproval(_ decision: String) {
        guard let current = approval else { return }
        approval = nil
        phase = .thinking
        statusText = decision == "approve" ? "Aprovado — executando..." : "Cancelado..."
        if decision == "approve" {
            triggerHaptic(.success)
        } else {
            triggerHaptic(.light)
        }
        onApprovalDecision?(current.turnId, current.approvalId, decision)
    }

    func toggleMute() {
        isMuted.toggle()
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

    func resetAll() {
        DispatchQueue.main.async {
            self.stopListeningInternal(clearTranscript: true)
            self.cancelSpeechInternal()
            self.approval = nil
            self.spokenCaption = ""
            self.errorMessage = nil
            self.phase = .idle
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
    private static func computeFrequencyBands(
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
