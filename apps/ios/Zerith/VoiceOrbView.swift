import SwiftUI
import UIKit

private func voiceStatusDisplay(_ voice: VoiceEngine) -> String {
    guard let start = voice.taskStartedAt else { return voice.statusText }
    switch voice.phase {
    case .thinking, .acting, .approval:
        let secs = max(0, Int(Date().timeIntervalSince(start)))
        return "\(voice.statusText) · \(secs)s"
    default:
        return voice.statusText
    }
}

/// Paleta cromática reativa por fase do Modo de Voz (estética obsidiana `#08090C` com aurora líquida).
private struct VoicePhasePalette {
    let primary: Color
    let secondary: Color
    let tertiary: Color
    let glow: Color
    let coreTop: Color
    let coreMid: Color
    let coreBottom: Color

    static func forPhase(_ phase: VoicePhase) -> VoicePhasePalette {
        switch phase {
        case .listening:
            return VoicePhasePalette(
                primary: Color(red: 0.44, green: 0.88, blue: 1.0),
                secondary: Color(red: 0.72, green: 0.94, blue: 1.0),
                tertiary: Color(red: 0.34, green: 0.56, blue: 1.0),
                glow: Color(red: 0.36, green: 0.84, blue: 1.0),
                coreTop: Color(red: 0.14, green: 0.30, blue: 0.42),
                coreMid: Color(red: 0.06, green: 0.13, blue: 0.22),
                coreBottom: Color(red: 0.03, green: 0.05, blue: 0.09)
            )
        case .thinking, .acting:
            return VoicePhasePalette(
                primary: Color(red: 0.54, green: 0.48, blue: 1.0),
                secondary: Color(red: 0.76, green: 0.44, blue: 1.0),
                tertiary: Color(red: 0.30, green: 0.62, blue: 1.0),
                glow: Color(red: 0.50, green: 0.42, blue: 0.98),
                coreTop: Color(red: 0.18, green: 0.15, blue: 0.38),
                coreMid: Color(red: 0.08, green: 0.07, blue: 0.19),
                coreBottom: Color(red: 0.03, green: 0.03, blue: 0.08)
            )
        case .speaking:
            return VoicePhasePalette(
                primary: Color(red: 0.26, green: 0.94, blue: 0.76),
                secondary: Color(red: 0.38, green: 0.88, blue: 1.0),
                tertiary: Color(red: 0.66, green: 1.0, blue: 0.88),
                glow: Color(red: 0.24, green: 0.90, blue: 0.76),
                coreTop: Color(red: 0.08, green: 0.30, blue: 0.28),
                coreMid: Color(red: 0.04, green: 0.14, blue: 0.16),
                coreBottom: Color(red: 0.02, green: 0.05, blue: 0.07)
            )
        case .approval:
            return VoicePhasePalette(
                primary: Color(red: 1.0, green: 0.74, blue: 0.30),
                secondary: Color(red: 1.0, green: 0.56, blue: 0.24),
                tertiary: Color(red: 1.0, green: 0.88, blue: 0.58),
                glow: Color(red: 0.98, green: 0.68, blue: 0.24),
                coreTop: Color(red: 0.34, green: 0.22, blue: 0.08),
                coreMid: Color(red: 0.16, green: 0.10, blue: 0.04),
                coreBottom: Color(red: 0.06, green: 0.04, blue: 0.03)
            )
        case .error:
            return VoicePhasePalette(
                primary: Color(red: 1.0, green: 0.38, blue: 0.42),
                secondary: Color(red: 0.98, green: 0.28, blue: 0.48),
                tertiary: Color(red: 1.0, green: 0.62, blue: 0.56),
                glow: Color(red: 0.96, green: 0.32, blue: 0.38),
                coreTop: Color(red: 0.34, green: 0.10, blue: 0.12),
                coreMid: Color(red: 0.16, green: 0.05, blue: 0.07),
                coreBottom: Color(red: 0.06, green: 0.03, blue: 0.04)
            )
        case .idle:
            return VoicePhasePalette(
                primary: Color(red: 0.56, green: 0.84, blue: 1.0),
                secondary: Color(red: 0.64, green: 0.58, blue: 0.98),
                tertiary: Color(red: 0.82, green: 0.92, blue: 1.0),
                glow: Color(red: 0.48, green: 0.72, blue: 0.98),
                coreTop: Color(red: 0.14, green: 0.16, blue: 0.24),
                coreMid: Color(red: 0.06, green: 0.08, blue: 0.12),
                coreBottom: Color(red: 0.03, green: 0.04, blue: 0.06)
            )
        }
    }
}

/// Camada flutuante + tela cheia imersiva do Modo de Voz (estilo ChatGPT / Apple Intelligence).
struct VoiceOrbOverlay: View {
    @ObservedObject var model: AppModel
    @ObservedObject var voice: VoiceEngine

    // Posição arrastável do orb compacto (relativa ao tamanho da tela).
    @State private var orbPosition: CGPoint = .zero
    @State private var hasPlacedOrb = false
    @State private var dragStart: CGPoint?

    private static let orbSize: CGFloat = 58
    private static let edgePadding: CGFloat = 14

    var body: some View {
        GeometryReader { geo in
            let safe = geo.safeAreaInsets
            let bounds = geo.size

            ZStack {
                if model.isVoiceExpanded {
                    VoiceFullscreenView(
                        voice: voice,
                        onClose: { closeExpanded() },
                        onOpenChat: {
                            closeExpanded()
                            voice.onOpenSession?()
                        }
                    )
                    .transition(.opacity.combined(with: .scale(scale: 0.95)))
                    .zIndex(2)
                } else {
                    compactOrbButton()
                        .position(clampedPosition(orbPosition, in: bounds, safe: safe))
                        .gesture(dragGesture(in: bounds, safe: safe))
                        .transition(.scale(scale: 0.85).combined(with: .opacity))
                        .zIndex(1)
                }
            }
            .onAppear {
                voice.isOverlayExpanded = model.isVoiceExpanded
                if !hasPlacedOrb {
                    orbPosition = defaultPosition(in: bounds, safe: safe)
                    hasPlacedOrb = true
                }
            }
        }
        .animation(.spring(response: 0.36, dampingFraction: 0.86), value: model.isVoiceExpanded)
        .onChange(of: model.isVoiceExpanded) { expanded in
            voice.isOverlayExpanded = expanded
        }
        .onChange(of: voice.phase) { newPhase in
            // Se chegar uma aprovação com o orb recolhido, expande automaticamente.
            if newPhase == .approval && !model.isVoiceExpanded {
                model.isVoiceExpanded = true
            }
        }
    }

    /// Botão flutuante autêntico: esfera de vidro obsidiana com plasma aurora + 4 barras de onda vivas.
    private func compactOrbButton() -> some View {
        let palette = VoicePhasePalette.forPhase(voice.phase)
        let isActive = voice.phase != .idle
        let ringGradient = LinearGradient(
            colors: [
                Color.white.opacity(isActive ? 0.65 : 0.38),
                palette.primary.opacity(isActive ? 0.72 : 0.28),
                Color.white.opacity(0.08),
            ],
            startPoint: .topLeading,
            endPoint: .bottomTrailing
        )

        return Button {
            UIImpactFeedbackGenerator(style: .light).impactOccurred()
            model.isVoiceExpanded = true
            if voice.phase == .idle {
                voice.startListening()
            }
        } label: {
            ZStack {
                Circle()
                    .fill(Color(red: 0.04, green: 0.05, blue: 0.08).opacity(0.92))
                    .frame(width: VoiceOrbOverlay.orbSize, height: VoiceOrbOverlay.orbSize)

                FluidVoiceOrb(phase: voice.phase, level: voice.audioLevel, size: VoiceOrbOverlay.orbSize)
                    .frame(width: VoiceOrbOverlay.orbSize, height: VoiceOrbOverlay.orbSize)

                CompactWaveformGlyph(phase: voice.phase, level: voice.audioLevel)
                    .frame(width: 24, height: 22)

                Circle()
                    .stroke(ringGradient, lineWidth: 1.25)
                    .frame(width: VoiceOrbOverlay.orbSize, height: VoiceOrbOverlay.orbSize)
            }
            .frame(width: VoiceOrbOverlay.orbSize, height: VoiceOrbOverlay.orbSize)
            .shadow(color: palette.glow.opacity(isActive ? 0.52 : 0.28), radius: isActive ? 18 : 12, x: 0, y: 4)
            .shadow(color: Color.black.opacity(0.62), radius: 14, x: 0, y: 8)
        }
        .buttonStyle(.plain)
        .accessibilityLabel("Modo de voz do Zerith")
        .accessibilityHint("Toque para falar com o Zerith ou arraste para mover.")
    }

    private func dragGesture(in bounds: CGSize, safe: EdgeInsets) -> some Gesture {
        DragGesture(minimumDistance: 6)
            .onChanged { value in
                if dragStart == nil {
                    dragStart = orbPosition
                }
                guard let start = dragStart else { return }
                let proposed = CGPoint(
                    x: start.x + value.translation.width,
                    y: start.y + value.translation.height
                )
                orbPosition = clampedPosition(proposed, in: bounds, safe: safe)
            }
            .onEnded { _ in
                dragStart = nil
                let snapLeft = orbPosition.x < bounds.width / 2
                let half = VoiceOrbOverlay.orbSize / 2
                let targetX = snapLeft
                    ? safe.leading + VoiceOrbOverlay.edgePadding + half
                    : bounds.width - safe.trailing - VoiceOrbOverlay.edgePadding - half
                withAnimation(.spring(response: 0.32, dampingFraction: 0.82)) {
                    orbPosition = clampedPosition(CGPoint(x: targetX, y: orbPosition.y), in: bounds, safe: safe)
                }
                UIImpactFeedbackGenerator(style: .soft).impactOccurred()
            }
    }

    private func defaultPosition(in bounds: CGSize, safe: EdgeInsets) -> CGPoint {
        let half = VoiceOrbOverlay.orbSize / 2
        return CGPoint(
            x: bounds.width - safe.trailing - VoiceOrbOverlay.edgePadding - half,
            y: bounds.height - safe.bottom - 148 - half
        )
    }

    private func clampedPosition(_ pt: CGPoint, in bounds: CGSize, safe: EdgeInsets) -> CGPoint {
        let half = VoiceOrbOverlay.orbSize / 2
        let minX = safe.leading + VoiceOrbOverlay.edgePadding + half
        let maxX = max(minX, bounds.width - safe.trailing - VoiceOrbOverlay.edgePadding - half)
        let minY = safe.top + 68 + half
        let maxY = max(minY, bounds.height - safe.bottom - 96 - half)
        return CGPoint(
            x: min(max(pt.x, minX), maxX),
            y: min(max(pt.y, minY), maxY)
        )
    }

    private func closeExpanded() {
        model.isVoiceExpanded = false
        if voice.isLiveModeActive {
            voice.stopGeminiLive()
        } else if voice.phase == .listening {
            voice.stopListening(clearTranscript: false)
        }
    }
}

/// 4 barras verticais animadas dentro do botão flutuante (substitui o ícone genérico de microfone).
private struct CompactWaveformGlyph: View {
    let phase: VoicePhase
    let level: Double

    var body: some View {
        TimelineView(.animation) { timeline in
            let t = timeline.date.timeIntervalSinceReferenceDate
            HStack(spacing: 3) {
                ForEach(0..<4, id: \.self) { index in
                    Capsule(style: .continuous)
                        .fill(barColor(for: index))
                        .frame(width: 2.8, height: barHeight(index: index, t: t))
                        .shadow(color: barGlowColor.opacity(0.65), radius: 3, x: 0, y: 0)
                }
            }
        }
    }

    private func barHeight(index: Int, t: TimeInterval) -> CGFloat {
        let baseWeights: [Double] = [0.58, 1.0, 0.82, 0.52]
        let weight = baseWeights[index]
        let energy = max(0, min(1, level))

        switch phase {
        case .listening, .speaking:
            let wave = abs(sin(t * 5.2 + Double(index) * 0.95))
            return CGFloat(6.0 + (7.5 + energy * 10.5) * weight * (0.45 + 0.55 * wave))
        case .thinking, .acting:
            let speed = phase == .acting ? 4.4 : 2.8
            let wave = 0.5 + 0.5 * sin(t * speed + Double(index) * 0.85)
            return CGFloat(5.5 + 11.5 * weight * wave)
        case .approval:
            let pulse = 0.65 + 0.35 * sin(t * 3.8 + Double(index) * 0.5)
            return CGFloat(7.0 + 10.0 * weight * pulse)
        case .error:
            return CGFloat(index == 1 || index == 2 ? 7.0 : 4.5)
        case .idle:
            let breathe = 0.55 + 0.45 * sin(t * 1.9 + Double(index) * 0.72)
            return CGFloat(6.0 + 11.0 * weight * breathe)
        }
    }

    private func barColor(for index: Int) -> Color {
        if phase == .approval {
            return Color(red: 1.0, green: 0.93, blue: 0.74)
        }
        if phase == .error {
            return Color(red: 1.0, green: 0.76, blue: 0.76)
        }
        return index == 1 || index == 2 ? Color.white : Color.white.opacity(0.88)
    }

    private var barGlowColor: Color {
        VoicePhasePalette.forPhase(phase).primary
    }
}

/// Visualizador de 5 barras reativo às bandas reais (graves/médios/agudos).
private struct VoiceBarsVisualizer: View {
    let phase: VoicePhase
    let level: Double
    let bass: Double
    let mid: Double
    let treble: Double

    var body: some View {
        let palette = VoicePhasePalette.forPhase(phase)
        TimelineView(.animation) { timeline in
            let t = timeline.date.timeIntervalSinceReferenceDate
            HStack(spacing: 5) {
                ForEach(0..<5, id: \.self) { index in
                    Capsule(style: .continuous)
                        .fill(
                            LinearGradient(
                                colors: [Color.white.opacity(0.95), palette.primary.opacity(0.85)],
                                startPoint: .top,
                                endPoint: .bottom
                            )
                        )
                        .frame(width: 3.5, height: barHeight(index: index, t: t))
                }
            }
            .frame(height: 28)
            .opacity(phase == .idle ? 0.42 : 0.95)
        }
    }

    private func barHeight(index: Int, t: TimeInterval) -> CGFloat {
        let bandValues: [Double] = [bass, mid, max(level, (bass + mid) * 0.55), mid, treble]
        let weights: [Double] = [0.68, 0.90, 1.0, 0.90, 0.72]
        let band = max(0, min(1, bandValues[index]))
        let w = weights[index]

        switch phase {
        case .listening, .speaking:
            let wave = abs(sin(t * 6.0 + Double(index) * 0.82))
            return CGFloat(5.0 + (6.0 + band * 21.0) * w * (0.42 + 0.58 * wave))
        case .thinking, .acting:
            let speed = phase == .acting ? 4.8 : 3.0
            let wave = 0.5 + 0.5 * sin(t * speed + Double(index) * 0.75)
            return CGFloat(5.0 + 14.0 * w * wave)
        case .approval:
            let pulse = 0.6 + 0.4 * sin(t * 4.0 + Double(index) * 0.55)
            return CGFloat(6.0 + 13.0 * w * pulse)
        case .error:
            return CGFloat(5.0 + 4.0 * w)
        case .idle:
            let breathe = 0.5 + 0.5 * sin(t * 1.7 + Double(index) * 0.6)
            return CGFloat(4.5 + 7.5 * w * breathe)
        }
    }
}

/// Fundo atmosférico radial suave que reage organicamente à fase atual.
private struct VoiceAmbientBackdrop: View {
    let phase: VoicePhase
    let level: Double

    var body: some View {
        let palette = VoicePhasePalette.forPhase(phase)
        let energy = max(0, min(1, level))

        ZStack {
            Color(red: 0.025, green: 0.030, blue: 0.045)
                .ignoresSafeArea()

            RadialGradient(
                gradient: Gradient(colors: [
                    palette.glow.opacity(phase == .idle ? 0.14 : 0.24 + energy * 0.16),
                    palette.secondary.opacity(phase == .idle ? 0.05 : 0.09),
                    Color.clear,
                ]),
                center: UnitPoint(x: 0.5, y: 0.42),
                startRadius: 20,
                endRadius: 340
            )
            .ignoresSafeArea()
            .animation(.easeInOut(duration: 0.65), value: phase)

            RadialGradient(
                gradient: Gradient(colors: [
                    palette.tertiary.opacity(0.08),
                    Color.clear,
                ]),
                center: UnitPoint(x: 0.5, y: 0.92),
                startRadius: 10,
                endRadius: 260
            )
            .ignoresSafeArea()
            .animation(.easeInOut(duration: 0.65), value: phase)
        }
    }
}

/// Tela cheia imersiva do Modo de Voz.
private struct VoiceFullscreenView: View {
    @ObservedObject var voice: VoiceEngine
    let onClose: () -> Void
    let onOpenChat: () -> Void

    @State private var isPressingOrb = false
    @State private var holdWorkItem: DispatchWorkItem?
    @State private var showCameraPicker = false

    private var formattedLiveStats: String {
        let secs = max(0, voice.liveElapsedSeconds)
        let mm = secs / 60
        let ss = secs % 60
        let timeStr = String(format: "%02d:%02d", mm, ss)
        let brl = String(format: "%.2f", voice.liveEstimatedCostBrl).replacingOccurrences(of: ".", with: ",")
        return "\(timeStr) · ~R$ \(brl)"
    }

    var body: some View {
        let palette = VoicePhasePalette.forPhase(voice.phase)

        ZStack {
            VoiceAmbientBackdrop(phase: voice.phase, level: voice.audioLevel)

            VStack(spacing: 0) {
                // Header translúcido minimalista
                HStack(spacing: 12) {
                    Button(action: onOpenChat) {
                        HStack(spacing: 6) {
                            Image(systemName: "bubble.left.and.text.bubble.right")
                                .font(.system(size: 12.5, weight: .semibold))
                            Text("Conversa")
                                .font(.system(size: 13, weight: .semibold))
                        }
                        .foregroundColor(ZerithPalette.labelPrimary)
                        .padding(.horizontal, 13)
                        .padding(.vertical, 8)
                        .background(Capsule().fill(Color.white.opacity(0.08)))
                        .overlay(Capsule().stroke(Color.white.opacity(0.14), lineWidth: 1))
                    }
                    .buttonStyle(.plain)

                    Spacer()

                    Button {
                        voice.cycleOrbStyle()
                    } label: {
                        HStack(spacing: 7) {
                            Circle()
                                .fill(voice.isLiveModeActive ? Color(red: 0.26, green: 0.94, blue: 0.76) : palette.primary)
                                .frame(width: 7, height: 7)
                                .shadow(color: (voice.isLiveModeActive ? Color(red: 0.26, green: 0.94, blue: 0.76) : palette.primary).opacity(0.85), radius: 5, x: 0, y: 0)
                            Text(voice.isLiveModeActive ? "Live · Duplex" : "Zerith Voz")
                                .font(.system(size: 14, weight: .semibold))
                                .foregroundColor(Color.white.opacity(0.92))
                        }
                        .padding(.horizontal, 12)
                        .padding(.vertical, 7)
                        .background(Capsule().fill(Color.white.opacity(0.05)))
                        .overlay(Capsule().stroke(Color.white.opacity(0.10), lineWidth: 1))
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel("Alternar estilo visual do orb")

                    Spacer()

                    Button(action: onClose) {
                        Image(systemName: "xmark")
                            .font(.system(size: 13.5, weight: .semibold))
                            .foregroundColor(ZerithPalette.labelPrimary)
                            .frame(width: 35, height: 35)
                            .background(Circle().fill(Color.white.opacity(0.08)))
                            .overlay(Circle().stroke(Color.white.opacity(0.14), lineWidth: 1))
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel("Fechar modo de voz")
                }
                .padding(.horizontal, 20)
                .padding(.top, 16)

                Spacer()

                // Orb central volumétrico (Metal em runtime; fallback automático para Canvas)
                // Toque rápido: iniciar/enviar · Segurar (0,28s+): Push-to-Talk para locais barulhentos.
                Group {
                    if MetalVoiceOrbView.isSupported {
                        MetalVoiceOrbView(
                            phase: voice.phase,
                            style: voice.orbStyle,
                            level: voice.audioLevel,
                            bass: voice.bassLevel,
                            mid: voice.midLevel,
                            treble: voice.trebleLevel
                        )
                    } else {
                        FluidVoiceOrb(phase: voice.phase, level: voice.audioLevel, size: 230)
                    }
                }
                .frame(width: 270, height: 270)
                .scaleEffect(isPressingOrb ? 0.96 : 1.0)
                .animation(.easeOut(duration: 0.14), value: isPressingOrb)
                .contentShape(Circle())
                .gesture(
                    DragGesture(minimumDistance: 0)
                        .onChanged { _ in
                            guard !isPressingOrb else { return }
                            isPressingOrb = true
                            if voice.isLiveModeActive && voice.isPushToTalk {
                                voice.setPttPressed(true)
                                return
                            }
                            let item = DispatchWorkItem {
                                voice.beginHoldToTalk()
                            }
                            holdWorkItem = item
                            DispatchQueue.main.asyncAfter(deadline: .now() + 0.28, execute: item)
                        }
                        .onEnded { _ in
                            holdWorkItem?.cancel()
                            holdWorkItem = nil
                            isPressingOrb = false
                            if voice.isLiveModeActive && voice.isPushToTalk {
                                voice.setPttPressed(false)
                                return
                            }
                            if voice.isHoldToTalk {
                                voice.endHoldToTalk()
                            } else {
                                handlePrimaryOrbTap()
                            }
                        }
                )
                .accessibilityLabel(voice.statusText)
                .accessibilityHint("Toque para falar ou segure para gravar e solte para enviar.")

                // Visualizador de ondas ao vivo logo abaixo do orb
                VoiceBarsVisualizer(
                    phase: voice.phase,
                    level: voice.audioLevel,
                    bass: voice.bassLevel,
                    mid: voice.midLevel,
                    treble: voice.trebleLevel
                )
                .padding(.top, 6)

                // Status + legenda viva
                VStack(spacing: 12) {
                    TimelineView(.periodic(from: .now, by: 1)) { _ in
                        Text(voiceStatusDisplay(voice))
                            .font(.system(size: 15, weight: .semibold))
                            .foregroundColor(statusColor)
                            .tracking(0.15)
                    }

                    if voice.isLiveModeActive && (voice.liveElapsedSeconds > 0 || voice.isReconnectingLive) {
                        HStack(spacing: 6) {
                            if voice.isReconnectingLive {
                                ProgressView()
                                    .progressViewStyle(.circular)
                                    .tint(palette.primary)
                                    .scaleEffect(0.65)
                                Text("Reconectando…")
                                    .font(.system(size: 11, weight: .semibold, design: .monospaced))
                                    .foregroundColor(palette.primary)
                            } else {
                                Text(formattedLiveStats)
                                    .font(.system(size: 11, weight: .medium, design: .monospaced))
                                    .foregroundColor(ZerithPalette.labelSecondary.opacity(0.9))
                            }
                        }
                        .padding(.horizontal, 10)
                        .padding(.vertical, 3)
                        .background(Capsule().fill(Color.white.opacity(0.05)))
                        .overlay(Capsule().stroke(Color.white.opacity(0.09), lineWidth: 1))
                    }

                    if let err = voice.errorMessage, !err.isEmpty {
                        Text(err)
                            .font(.system(size: 14))
                            .foregroundColor(Color(red: 1.0, green: 0.62, blue: 0.62))
                            .multilineTextAlignment(.center)
                            .padding(.horizontal, 28)
                    } else if !voice.conversationFeed.isEmpty || !voice.transcript.isEmpty || !voice.spokenCaption.isEmpty {
                        ScrollViewReader { proxy in
                            ScrollView(.vertical, showsIndicators: false) {
                                VStack(spacing: 8) {
                                    ForEach(voice.conversationFeed.suffix(12)) { entry in
                                        HStack {
                                            if entry.role == "user" { Spacer(minLength: 36) }
                                            Text(entry.text)
                                                .font(.system(size: 13.5, weight: entry.role == "user" ? .medium : .regular))
                                                .foregroundColor(entry.role == "user" ? .white : Color.white.opacity(0.88))
                                                .padding(.horizontal, 12)
                                                .padding(.vertical, 8)
                                                .background(
                                                    RoundedRectangle(cornerRadius: 14, style: .continuous)
                                                        .fill(entry.role == "user" ? palette.primary.opacity(0.18) : Color.white.opacity(0.06))
                                                )
                                                .overlay(
                                                    RoundedRectangle(cornerRadius: 14, style: .continuous)
                                                        .stroke(entry.role == "user" ? palette.primary.opacity(0.32) : Color.white.opacity(0.08), lineWidth: 1)
                                                )
                                            if entry.role != "user" { Spacer(minLength: 36) }
                                        }
                                        .id(entry.id)
                                    }

                                    if voice.phase == .listening || voice.phase == .thinking || voice.phase == .acting {
                                        if voice.phase == .acting && !voice.spokenCaption.isEmpty {
                                            HStack {
                                                Text(voice.spokenCaption)
                                                    .font(.system(size: 14.5))
                                                    .foregroundColor(Color.white.opacity(0.94))
                                                    .multilineTextAlignment(.leading)
                                                Spacer(minLength: 28)
                                            }
                                            .id("live-bottom")
                                        } else if !voice.transcript.isEmpty {
                                            HStack {
                                                Spacer(minLength: 28)
                                                Text(voice.transcript)
                                                    .font(.system(size: 15.5, weight: .medium))
                                                    .foregroundColor(.white)
                                                    .multilineTextAlignment(.trailing)
                                            }
                                            .id("live-bottom")
                                        } else if !voice.spokenCaption.isEmpty {
                                            HStack {
                                                Text(voice.spokenCaption)
                                                    .font(.system(size: 14.5))
                                                    .foregroundColor(Color.white.opacity(0.94))
                                                    .multilineTextAlignment(.leading)
                                                Spacer(minLength: 28)
                                            }
                                            .id("live-bottom")
                                        }
                                    } else if !voice.spokenCaption.isEmpty {
                                        HStack {
                                            Text(voice.spokenCaption)
                                                .font(.system(size: 14.5))
                                                .foregroundColor(Color.white.opacity(0.94))
                                                .multilineTextAlignment(.leading)
                                            Spacer(minLength: 28)
                                        }
                                        .id("live-bottom")
                                    }
                                }
                                .padding(.horizontal, 22)
                                .padding(.vertical, 4)
                            }
                            .frame(maxHeight: 168)
                            .onChange(of: voice.conversationFeed.count) { _ in
                                withAnimation(.easeOut(duration: 0.2)) {
                                    proxy.scrollTo(voice.conversationFeed.last?.id, anchor: .bottom)
                                }
                            }
                            .onChange(of: voice.transcript) { _ in
                                proxy.scrollTo("live-bottom", anchor: .bottom)
                            }
                            .onChange(of: voice.spokenCaption) { _ in
                                proxy.scrollTo("live-bottom", anchor: .bottom)
                            }
                        }
                    } else {
                        Text("Ex.: \"abra o Google no meu computador\" ou \"grave a ONT disponível para Amauri\"")
                            .font(.system(size: 14))
                            .foregroundColor(ZerithPalette.labelSecondary)
                            .multilineTextAlignment(.center)
                            .padding(.horizontal, 36)
                    }
                }
                .frame(minHeight: 112)
                .padding(.top, 18)

                // Mini-card ao vivo de ferramentas executadas pelo Zerith em segundo plano
                if !voice.activeTools.isEmpty {
                    Button(action: onOpenChat) {
                        VStack(alignment: .leading, spacing: 6) {
                            if let started = voice.taskStartedAt {
                                TimelineView(.periodic(from: .now, by: 1)) { _ in
                                    let secs = max(0, Int(Date().timeIntervalSince(started)))
                                    Text("Zerith executando há \(secs)s")
                                        .font(.system(size: 10.5, weight: .semibold, design: .monospaced))
                                        .foregroundColor(ZerithPalette.labelSecondary)
                                }
                            }
                            ForEach(voice.activeTools.suffix(2)) { tool in
                                HStack(spacing: 8) {
                                    if tool.status == "running" {
                                        ProgressView()
                                            .progressViewStyle(.circular)
                                            .tint(palette.primary)
                                            .scaleEffect(0.68)
                                            .frame(width: 14, height: 14)
                                    } else if tool.status == "ok" {
                                        Image(systemName: "checkmark.circle.fill")
                                            .font(.system(size: 12.5))
                                            .foregroundColor(Color(red: 0.26, green: 0.94, blue: 0.76))
                                    } else {
                                        Image(systemName: "xmark.circle.fill")
                                            .font(.system(size: 12.5))
                                            .foregroundColor(Color(red: 1.0, green: 0.45, blue: 0.45))
                                    }
                                    Text(tool.name)
                                        .font(.system(size: 12, weight: .semibold))
                                        .foregroundColor(.white)
                                        .lineLimit(1)
                                    if !tool.summary.isEmpty {
                                        Text(tool.summary)
                                            .font(.system(size: 11.5, design: .monospaced))
                                            .foregroundColor(ZerithPalette.labelSecondary)
                                            .lineLimit(1)
                                            .truncationMode(.tail)
                                    }
                                    Spacer(minLength: 0)
                                }
                            }
                        }
                        .padding(.horizontal, 13)
                        .padding(.vertical, 9)
                        .background(
                            RoundedRectangle(cornerRadius: 14, style: .continuous)
                                .fill(Color.white.opacity(0.06))
                                .overlay(
                                    RoundedRectangle(cornerRadius: 14, style: .continuous)
                                        .stroke(Color.white.opacity(0.12), lineWidth: 1)
                                )
                        )
                        .padding(.horizontal, 24)
                    }
                    .buttonStyle(.plain)
                    .padding(.top, 10)
                    .accessibilityLabel("Ver execução de ferramentas na conversa")
                }

                // Card de aprovação dentro do modo de voz
                if let approval = voice.approval {
                    VStack(alignment: .leading, spacing: 10) {
                        Text(approval.title)
                            .font(.system(size: 14, weight: .semibold))
                            .foregroundColor(.white)
                        Text(approval.detail)
                            .font(.system(size: 12.5, design: .monospaced))
                            .foregroundColor(ZerithPalette.labelSecondary)
                            .lineLimit(4)
                        HStack(spacing: 10) {
                            Button {
                                voice.respondApproval("deny")
                            } label: {
                                Text("Negar")
                                    .font(.system(size: 14, weight: .semibold))
                                    .foregroundColor(.white)
                                    .frame(maxWidth: .infinity)
                                    .padding(.vertical, 11)
                                    .background(RoundedRectangle(cornerRadius: 12, style: .continuous).fill(Color.white.opacity(0.10)))
                            }
                            .buttonStyle(.plain)

                            Button {
                                voice.respondApproval("approve")
                            } label: {
                                Text("Aprovar")
                                    .font(.system(size: 14, weight: .semibold))
                                    .foregroundColor(.black)
                                    .frame(maxWidth: .infinity)
                                    .padding(.vertical, 11)
                                    .background(RoundedRectangle(cornerRadius: 12, style: .continuous).fill(Color.white))
                            }
                            .buttonStyle(.plain)
                        }
                    }
                    .padding(16)
                    .background(
                        RoundedRectangle(cornerRadius: 18, style: .continuous)
                            .fill(Color.white.opacity(0.06))
                            .overlay(
                                RoundedRectangle(cornerRadius: 18, style: .continuous)
                                    .stroke(Color(red: 1.0, green: 0.74, blue: 0.30).opacity(0.50), lineWidth: 1)
                            )
                    )
                    .padding(.horizontal, 22)
                    .padding(.top, 12)
                }

                Spacer()

                // Controles de campo em Live (Mão livre / PTT, Mic Mudo, Foto sob demanda)
                if voice.isLiveModeActive {
                    HStack(spacing: 8) {
                        Button {
                            voice.togglePushToTalk()
                        } label: {
                            HStack(spacing: 5) {
                                Image(systemName: voice.isPushToTalk ? "hand.tap.fill" : "waveform.path")
                                    .font(.system(size: 11.5, weight: .semibold))
                                Text(voice.isPushToTalk ? "PTT ativo" : "Mão livre")
                                    .font(.system(size: 12, weight: .semibold))
                            }
                            .foregroundColor(voice.isPushToTalk ? palette.primary : (voice.turnMode == "autoSafe" ? Color(red: 0.26, green: 0.94, blue: 0.76) : ZerithPalette.labelSecondary))
                            .padding(.horizontal, 12)
                            .padding(.vertical, 7)
                            .background(Capsule(style: .continuous).fill(Color.white.opacity(voice.isPushToTalk ? 0.12 : 0.05)))
                            .overlay(Capsule(style: .continuous).stroke(Color.white.opacity(voice.isPushToTalk ? 0.28 : 0.10), lineWidth: 1))
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel("Alternar entre mão livre e segurar para falar")

                        Button {
                            voice.toggleMicMute()
                        } label: {
                            HStack(spacing: 5) {
                                Image(systemName: voice.isMicMuted ? "mic.slash.fill" : "mic.fill")
                                    .font(.system(size: 11.5, weight: .semibold))
                                Text(voice.isMicMuted ? "Mic mudo" : "Mic")
                                    .font(.system(size: 12, weight: .semibold))
                            }
                            .foregroundColor(voice.isMicMuted ? Color(red: 1.0, green: 0.56, blue: 0.56) : ZerithPalette.labelSecondary)
                            .padding(.horizontal, 12)
                            .padding(.vertical, 7)
                            .background(Capsule(style: .continuous).fill(voice.isMicMuted ? Color.red.opacity(0.16) : Color.white.opacity(0.05)))
                            .overlay(Capsule(style: .continuous).stroke(voice.isMicMuted ? Color.red.opacity(0.38) : Color.white.opacity(0.10), lineWidth: 1))
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel(voice.isMicMuted ? "Reativar microfone" : "Silenciar microfone")

                        Button {
                            showCameraPicker = true
                        } label: {
                            HStack(spacing: 5) {
                                Image(systemName: "camera.fill")
                                    .font(.system(size: 11.5, weight: .semibold))
                                Text("Foto")
                                    .font(.system(size: 12, weight: .semibold))
                            }
                            .foregroundColor(.white)
                            .padding(.horizontal, 12)
                            .padding(.vertical, 7)
                            .background(Capsule(style: .continuous).fill(Color.white.opacity(0.08)))
                            .overlay(Capsule(style: .continuous).stroke(Color.white.opacity(0.16), lineWidth: 1))
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel("Enviar foto ao Gemini Live")
                    }
                    .padding(.bottom, 12)
                } else {
                    Button {
                        voice.toggleContinuousMode()
                    } label: {
                        HStack(spacing: 6) {
                            Image(systemName: "infinity")
                                .font(.system(size: 12, weight: .semibold))
                            Text(voice.continuousMode ? "Modo contínuo ativo" : "Modo contínuo")
                                .font(.system(size: 12, weight: .semibold))
                        }
                        .foregroundColor(voice.continuousMode ? palette.primary : ZerithPalette.labelSecondary)
                        .padding(.horizontal, 13)
                        .padding(.vertical, 7)
                        .background(
                            Capsule(style: .continuous)
                                .fill(voice.continuousMode ? palette.primary.opacity(0.14) : Color.white.opacity(0.05))
                        )
                        .overlay(
                            Capsule(style: .continuous)
                                .stroke(voice.continuousMode ? palette.primary.opacity(0.45) : Color.white.opacity(0.10), lineWidth: 1)
                        )
                    }
                    .buttonStyle(.plain)
                    .padding(.bottom, 12)
                    .accessibilityLabel("Alternar modo contínuo mãos-livres")
                }

                // Dock inferior em vidro fosco
                HStack(spacing: 22) {
                    Button {
                        voice.toggleMute()
                    } label: {
                        Image(systemName: voice.isMuted ? "speaker.slash.fill" : "speaker.wave.2.fill")
                            .font(.system(size: 18, weight: .semibold))
                            .foregroundColor(voice.isMuted ? Color(red: 1.0, green: 0.56, blue: 0.56) : .white)
                            .frame(width: 52, height: 52)
                            .background(Circle().fill(Color.white.opacity(0.08)))
                            .overlay(Circle().stroke(Color.white.opacity(0.12), lineWidth: 1))
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel(voice.isMuted ? "Ativar voz" : "Silenciar voz")

                    Group {
                        if voice.isLiveModeActive && voice.isPushToTalk {
                            Image(systemName: voice.isPttPressed ? "mic.fill" : "hand.tap.fill")
                                .font(.system(size: 24, weight: .semibold))
                                .foregroundColor(voice.isPttPressed ? .white : .black)
                                .frame(width: 68, height: 68)
                                .background(
                                    Circle()
                                        .fill(
                                            voice.isPttPressed
                                                ? LinearGradient(colors: [palette.primary, palette.secondary], startPoint: .topLeading, endPoint: .bottomTrailing)
                                                : LinearGradient(colors: [Color.white, Color(red: 0.88, green: 0.94, blue: 1.0)], startPoint: .topLeading, endPoint: .bottomTrailing)
                                        )
                                )
                                .scaleEffect(voice.isPttPressed ? 1.08 : 1.0)
                                .animation(.easeOut(duration: 0.12), value: voice.isPttPressed)
                                .shadow(color: palette.glow.opacity(voice.isPttPressed ? 0.85 : 0.45), radius: voice.isPttPressed ? 24 : 16, x: 0, y: 0)
                                .gesture(
                                    DragGesture(minimumDistance: 0)
                                        .onChanged { _ in
                                            if !voice.isPttPressed {
                                                voice.setPttPressed(true)
                                            }
                                        }
                                        .onEnded { _ in
                                            voice.setPttPressed(false)
                                        }
                                )
                                .accessibilityLabel("Segure para falar")
                        } else {
                            Button {
                                handlePrimaryOrbTap()
                            } label: {
                                Image(systemName: primaryButtonIcon)
                                    .font(.system(size: 24, weight: .semibold))
                                    .foregroundColor(.black)
                                    .frame(width: 68, height: 68)
                                    .background(
                                        Circle()
                                            .fill(
                                                LinearGradient(
                                                    colors: [Color.white, Color(red: 0.88, green: 0.94, blue: 1.0)],
                                                    startPoint: .topLeading,
                                                    endPoint: .bottomTrailing
                                                )
                                            )
                                    )
                                    .shadow(color: palette.glow.opacity(0.50), radius: 18, x: 0, y: 0)
                            }
                            .buttonStyle(.plain)
                            .accessibilityLabel(primaryButtonLabel)
                        }
                    }

                    Button {
                        voice.interrupt()
                    } label: {
                        Image(systemName: "stop.fill")
                            .font(.system(size: 16.5, weight: .semibold))
                            .foregroundColor(.white)
                            .frame(width: 52, height: 52)
                            .background(Circle().fill(Color.white.opacity(0.08)))
                            .overlay(Circle().stroke(Color.white.opacity(0.12), lineWidth: 1))
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel("Parar")
                }
                .padding(.horizontal, 18)
                .padding(.vertical, 12)
                .background(
                    Capsule(style: .continuous)
                        .fill(Color.white.opacity(0.06))
                        .overlay(Capsule(style: .continuous).stroke(Color.white.opacity(0.14), lineWidth: 1))
                )
                .shadow(color: Color.black.opacity(0.45), radius: 22, x: 0, y: 10)
                .padding(.bottom, 30)
            }
        }
        .onDisappear {
            UIApplication.shared.isIdleTimerDisabled = false
        }
        .sheet(isPresented: $showCameraPicker) {
            CameraSnapshotPicker(
                sourceType: CameraSnapshotPicker.preferredSourceType,
                onPicked: { jpegData in
                    showCameraPicker = false
                    voice.sendLiveImageSnapshot(jpegData)
                },
                onCancel: {
                    showCameraPicker = false
                }
            )
            .ignoresSafeArea()
        }
    }

    private func handlePrimaryOrbTap() {
        if voice.isLiveStandby {
            voice.wakeLive()
            return
        }
        if voice.isLiveModeActive && voice.phase == .speaking {
            voice.interruptLiveSpeechOnly()
            return
        }
        if voice.isLiveModeActive && voice.phase != .approval {
            voice.toggleMicMute()
            return
        }
        switch voice.phase {
        case .listening:
            if voice.transcript.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                voice.stopListening(clearTranscript: true)
            } else {
                voice.commitListeningNow()
            }
        case .speaking:
            voice.interrupt()
            voice.startListening()
        case .thinking, .acting:
            // Adds to the running task. Stopping it has its own button.
            voice.startListening()
        case .approval:
            break
        case .idle, .error:
            voice.startListening()
        }
    }

    private var primaryButtonIcon: String {
        if voice.isLiveModeActive && voice.phase == .speaking {
            return "hand.raised.fill"
        }
        if voice.isLiveModeActive && !voice.isLiveStandby && voice.phase != .approval {
            // What the tap does here is mute the microphone.
            return voice.isMicMuted ? "mic.slash.fill" : "mic.fill"
        }
        switch voice.phase {
        case .listening: return "arrow.up"
        case .thinking, .acting: return "mic.fill"
        default: return "waveform"
        }
    }

    private var primaryButtonLabel: String {
        if voice.isLiveModeActive && voice.phase == .speaking {
            return "Cortar fala"
        }
        if voice.isLiveModeActive && !voice.isLiveStandby && voice.phase != .approval {
            return voice.isMicMuted ? "Reativar microfone" : "Silenciar microfone"
        }
        switch voice.phase {
        case .listening: return "Enviar agora"
        case .speaking: return "Interromper e falar"
        case .thinking, .acting: return "Complementar a tarefa"
        default: return "Falar"
        }
    }

    private var statusColor: Color {
        switch voice.phase {
        case .approval: return Color(red: 1.0, green: 0.78, blue: 0.42)
        case .error: return Color(red: 1.0, green: 0.56, blue: 0.56)
        case .listening, .speaking: return .white
        case .thinking, .acting: return Color(red: 0.80, green: 0.78, blue: 1.0)
        case .idle: return ZerithPalette.labelSecondary
        }
    }
}

/// Orb volumétrico de plasma/aurora em vidro líquido (`Canvas` + `TimelineView`, 100% Swift 5 / iOS 16).
struct FluidVoiceOrb: View {
    let phase: VoicePhase
    let level: Double
    let size: CGFloat

    var body: some View {
        TimelineView(.animation) { timeline in
            let t = timeline.date.timeIntervalSinceReferenceDate
            Canvas { context, canvasSize in
                drawOrb(into: context, canvasSize: canvasSize, t: t)
            }
        }
    }

    private func drawOrb(into context: GraphicsContext, canvasSize: CGSize, t: TimeInterval) {
        let palette = VoicePhasePalette.forPhase(phase)
        let center = CGPoint(x: canvasSize.width / 2, y: canvasSize.height / 2)
        let isCompact = size <= 80
        let baseRadius = min(canvasSize.width, canvasSize.height) * (isCompact ? 0.47 : 0.37)
        let energy = max(0, min(1, level))
        let speed: Double = (phase == .listening || phase == .speaking) ? 3.4 : ((phase == .thinking || phase == .acting) ? 2.4 : 1.1)
        let breath: CGFloat = CGFloat(1.0 + 0.025 * sin(t * speed) + energy * (isCompact ? 0.04 : 0.12))
        let r = baseRadius * breath

        if !isCompact {
            drawOuterHalo(into: context, center: center, r: r, energy: energy, palette: palette)
            drawRipples(into: context, center: center, r: r, t: t, energy: energy, palette: palette)
        }

        let orbRect = CGRect(x: center.x - r, y: center.y - r, width: r * 2, height: r * 2)
        let spherePath = Path(ellipseIn: orbRect)

        // Base vítrea profunda clipada na esfera (cópia por valor — compatível com Swift 5 / iOS 16).
        var clipped = context
        clipped.clip(to: spherePath)
        clipped.fill(
            spherePath,
            with: .radialGradient(
                Gradient(colors: [palette.coreTop, palette.coreMid, palette.coreBottom]),
                center: CGPoint(x: center.x - r * 0.22, y: center.y - r * 0.28),
                startRadius: r * 0.04,
                endRadius: r * 1.18
            )
        )

        drawPlasmaLobes(into: clipped, center: center, r: r, t: t, energy: energy, isCompact: isCompact, palette: palette)
        drawGlassHighlights(into: context, spherePath: spherePath, center: center, r: r, isCompact: isCompact, palette: palette)

        // Arco orbital elegante enquanto pensa ou executa ferramentas.
        if (phase == .thinking || phase == .acting) && !isCompact {
            drawThinkingArc(into: context, center: center, r: r, t: t, palette: palette)
        }
    }

    private func drawOuterHalo(
        into context: GraphicsContext,
        center: CGPoint,
        r: CGFloat,
        energy: Double,
        palette: VoicePhasePalette
    ) {
        let haloR = r * CGFloat(1.58 + energy * 0.18)
        let haloRect = CGRect(x: center.x - haloR, y: center.y - haloR, width: haloR * 2, height: haloR * 2)
        context.fill(
            Path(ellipseIn: haloRect),
            with: .radialGradient(
                Gradient(colors: [
                    palette.glow.opacity(phase == .idle ? 0.18 : 0.34 + energy * 0.20),
                    palette.secondary.opacity(phase == .idle ? 0.05 : 0.12),
                    Color.clear,
                ]),
                center: center,
                startRadius: r * 0.55,
                endRadius: haloR
            )
        )
    }

    private func drawRipples(
        into context: GraphicsContext,
        center: CGPoint,
        r: CGFloat,
        t: TimeInterval,
        energy: Double,
        palette: VoicePhasePalette
    ) {
        guard phase == .listening || phase == .speaking || phase == .approval else { return }
        let cycleRate: Double = phase == .speaking ? 0.62 : 0.44
        for i in 0..<2 {
            let progress = (t * cycleRate + Double(i) * 0.5).truncatingRemainder(dividingBy: 1.0)
            let ringR = r * (1.03 + CGFloat(progress) * (0.34 + CGFloat(energy) * 0.16))
            let alpha = (1.0 - progress) * (0.28 + energy * 0.26)
            let rect = CGRect(x: center.x - ringR, y: center.y - ringR, width: ringR * 2, height: ringR * 2)
            context.stroke(
                Path(ellipseIn: rect),
                with: .color(palette.primary.opacity(alpha)),
                lineWidth: 1.4
            )
        }
    }

    private func drawPlasmaLobes(
        into clipped: GraphicsContext,
        center: CGPoint,
        r: CGFloat,
        t: TimeInterval,
        energy: Double,
        isCompact: Bool,
        palette: VoicePhasePalette
    ) {
        var plasma = clipped
        plasma.blendMode = .plusLighter
        plasma.addFilter(.blur(radius: max(4, r * (isCompact ? 0.22 : 0.20))))

        let lobeColors: [Color] = [
            palette.primary,
            palette.secondary,
            palette.tertiary,
            palette.primary,
            palette.secondary,
            Color.white,
        ]
        let speedMult: Double = phase == .acting ? 1.85 : (phase == .speaking || phase == .listening ? 1.35 : 0.72)

        for i in 0..<6 {
            let idx = Double(i)
            let angle = t * (0.68 + idx * 0.21) * speedMult + idx * 1.05
            let orbit = r * CGFloat(0.26 + 0.12 * sin(t * 0.8 + idx) + energy * 0.14)
            let lx = center.x + CGFloat(cos(angle)) * orbit
            let ly = center.y + CGFloat(sin(angle * 1.14 + idx * 0.4)) * orbit
            let lr = r * (0.48 + 0.12 * CGFloat(sin(t * 1.35 + idx * 1.3)) + CGFloat(energy) * 0.12)
            let rect = CGRect(x: lx - lr, y: ly - lr, width: lr * 2, height: lr * 2)
            let opacity: Double = i == 5 ? (0.18 + energy * 0.22) : (isCompact ? 0.34 : 0.38 + energy * 0.22)

            plasma.fill(
                Path(ellipseIn: rect),
                with: .radialGradient(
                    Gradient(colors: [
                        lobeColors[i].opacity(opacity),
                        lobeColors[i].opacity(0.0),
                    ]),
                    center: CGPoint(x: lx, y: ly),
                    startRadius: 0,
                    endRadius: lr
                )
            )
        }
    }

    private func drawGlassHighlights(
        into context: GraphicsContext,
        spherePath: Path,
        center: CGPoint,
        r: CGFloat,
        isCompact: Bool,
        palette: VoicePhasePalette
    ) {
        // Reflexo especular crescente no topo-esquerdo da esfera de vidro.
        let specW = r * 1.10
        let specH = r * 0.56
        let specRect = CGRect(x: center.x - r * 0.58, y: center.y - r * 0.84, width: specW, height: specH)
        var specContext = context
        specContext.clip(to: spherePath)
        specContext.fill(
            Path(ellipseIn: specRect),
            with: .linearGradient(
                Gradient(colors: [
                    Color.white.opacity(isCompact ? 0.26 : 0.34),
                    Color.white.opacity(0.0),
                ]),
                startPoint: CGPoint(x: center.x - r * 0.2, y: center.y - r * 0.90),
                endPoint: CGPoint(x: center.x, y: center.y - r * 0.18)
            )
        )

        // Borda interna luminosa (rim light).
        context.stroke(
            spherePath,
            with: .linearGradient(
                Gradient(colors: [
                    Color.white.opacity(phase == .idle ? 0.38 : 0.65),
                    palette.primary.opacity(phase == .idle ? 0.25 : 0.58),
                    Color.white.opacity(0.10),
                ]),
                startPoint: CGPoint(x: center.x - r, y: center.y - r),
                endPoint: CGPoint(x: center.x + r, y: center.y + r)
            ),
            lineWidth: max(1.0, size * 0.011)
        )
    }

    private func drawThinkingArc(
        into context: GraphicsContext,
        center: CGPoint,
        r: CGFloat,
        t: TimeInterval,
        palette: VoicePhasePalette
    ) {
        let degSpeed: Double = phase == .acting ? 240 : 145
        let startDeg = (t * degSpeed).truncatingRemainder(dividingBy: 360)
        var arc = Path()
        arc.addArc(
            center: center,
            radius: r * 1.12,
            startAngle: .degrees(startDeg),
            endAngle: .degrees(startDeg + 108),
            clockwise: false
        )
        context.stroke(
            arc,
            with: .linearGradient(
                Gradient(colors: [palette.primary.opacity(0.0), palette.secondary, Color.white]),
                startPoint: CGPoint(x: center.x - r, y: center.y),
                endPoint: CGPoint(x: center.x + r, y: center.y)
            ),
            style: StrokeStyle(lineWidth: 2.4, lineCap: .round)
        )
    }
}
