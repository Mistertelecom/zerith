import AVFoundation
import Speech

/// Waits for the name "Zerith" while the Live session is closed.
///
/// Runs only on segments the voice detector marked as speech, and on the
/// device when it can (`supportsOnDeviceRecognition`), so waiting costs nothing.
final class WakeListener {
    /// Called on the main thread, once per `arm()`.
    var onWake: (() -> Void)?

    static var isUsable: Bool {
        SFSpeechRecognizer.authorizationStatus() == .authorized
    }

    private let queue = DispatchQueue(label: "com.zerith.mobile.wake")
    private let recognizer = SFSpeechRecognizer(locale: Locale(identifier: "pt-BR"))
    private var armed = false
    private var request: SFSpeechAudioBufferRecognitionRequest?
    private var task: SFSpeechRecognitionTask?
    /// Changes with every segment; a late callback of an old one is ignored.
    private var segment = 0
    private var recent: [AVAudioPCMBuffer] = []
    private var openedAt = Date.distantPast
    private var lastSpeechAt = Date.distantPast

    /// Audio before the detector fires, so the first syllable is not lost.
    private static let recentSeconds = 0.8
    private static let silenceToClose: TimeInterval = 1.2
    private static let longestSegment: TimeInterval = 20

    func arm() {
        queue.async {
            self.reset()
            self.armed = true
        }
    }

    func disarm() {
        queue.async {
            self.reset()
            self.armed = false
        }
    }

    /// `buffer` must not be reused by the caller.
    func feed(_ buffer: AVAudioPCMBuffer, isSpeech: Bool) {
        queue.async {
            guard self.armed else { return }
            let now = Date()
            if isSpeech { self.lastSpeechAt = now }
            if let request = self.request {
                request.append(buffer)
                if now.timeIntervalSince(self.lastSpeechAt) > WakeListener.silenceToClose
                    || now.timeIntervalSince(self.openedAt) > WakeListener.longestSegment {
                    // The task stays: its last words may still arrive.
                    request.endAudio()
                    self.request = nil
                }
                return
            }
            self.recent.append(buffer)
            var seconds = self.recent.reduce(0.0) { $0 + Double($1.frameLength) / $1.format.sampleRate }
            while seconds > WakeListener.recentSeconds, self.recent.count > 1 {
                let dropped = self.recent.removeFirst()
                seconds -= Double(dropped.frameLength) / dropped.format.sampleRate
            }
            if isSpeech { self.open(now) }
        }
    }

    private func open(_ now: Date) {
        guard let recognizer = recognizer, recognizer.isAvailable else { return }
        task?.cancel()
        segment += 1
        let current = segment
        let request = SFSpeechAudioBufferRecognitionRequest()
        request.shouldReportPartialResults = true
        request.requiresOnDeviceRecognition = recognizer.supportsOnDeviceRecognition
        request.contextualStrings = ["Zerith"]
        for buffer in recent { request.append(buffer) }
        recent.removeAll()
        self.request = request
        openedAt = now
        task = recognizer.recognitionTask(with: request) { [weak self] result, error in
            guard let self = self else { return }
            let heard = result?.bestTranscription.formattedString ?? ""
            let failed = error != nil
            self.queue.async {
                guard self.armed, self.segment == current else { return }
                if VoiceWake.matches(heard) {
                    self.armed = false
                    self.reset()
                    DispatchQueue.main.async { self.onWake?() }
                } else if failed {
                    self.request = nil
                    self.task = nil
                }
            }
        }
    }

    private func reset() {
        segment += 1
        request?.endAudio()
        request = nil
        task?.cancel()
        task = nil
        recent.removeAll()
    }
}
