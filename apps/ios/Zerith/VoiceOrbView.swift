import SwiftUI
import UIKit

/// Camada flutuante + tela cheia do Modo de Voz (estilo ChatGPT Voice Mode),
/// alinhada à estética monocromática obsidiana `#08090C` do Zerith.
struct VoiceOrbOverlay: View {
    @ObservedObject var model: AppModel
    @ObservedObject var voice: VoiceEngine

    // Posição arrastável do orb compacto (relativa ao tamanho da tela).
    @State private var orbPosition: CGPoint = .zero
    @State private var hasPlacedOrb = false
    @State private var dragStart: CGPoint?

    private static let orbSize: CGFloat = 56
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
                    .transition(.opacity.combined(with: .scale(scale: 0.96)))
                    .zIndex(2)
                } else {
                    compactOrbButton(bounds: bounds, safe: safe)
                        .position(clampedPosition(orbPosition, in: bounds, safe: safe))
                        .gesture(dragGesture(in: bounds, safe: safe))
                        .transition(.scale.combined(with: .opacity))
                        .zIndex(1)
                }
            }
            .onAppear {
                if !hasPlacedOrb {
                    orbPosition = defaultPosition(in: bounds, safe: safe)
                    hasPlacedOrb = true
                }
            }
        }
        .animation(.spring(response: 0.34, dampingFraction: 0.86), value: model.isVoiceExpanded)
        .onChange(of: voice.phase) { newPhase in
            // Se chegar uma aprovação com o orb recolhido, expande automaticamente.
            if newPhase == .approval && !model.isVoiceExpanded {
                model.isVoiceExpanded = true
            }
        }
    }

    private func compactOrbButton(bounds: CGSize, safe: EdgeInsets) -> some View {
        Button {
            UIImpactFeedbackGenerator(style: .light).impactOccurred()
            model.isVoiceExpanded = true
            if voice.phase == .idle {
                voice.startListening()
            }
        } label: {
            ZStack {
                FluidVoiceOrb(phase: voice.phase, level: voice.audioLevel, size: VoiceOrbOverlay.orbSize)
                Image(systemName: compactIcon)
                    .font(.system(size: 18, weight: .semibold))
                    .foregroundColor(voice.phase == .listening || voice.phase == .speaking ? .black : .white)
            }
            .frame(width: VoiceOrbOverlay.orbSize, height: VoiceOrbOverlay.orbSize)
            .shadow(color: Color.black.opacity(0.55), radius: 14, x: 0, y: 6)
        }
        .buttonStyle(.plain)
        .accessibilityLabel("Modo de voz do Zerith")
        .accessibilityHint("Toque para falar com o Zerith ou arraste para mover.")
    }

    private var compactIcon: String {
        switch voice.phase {
        case .listening: return "waveform"
        case .speaking: return "waveform.circle.fill"
        case .thinking, .acting: return "ellipsis"
        case .approval: return "exclamationmark"
        case .error: return "mic.slash"
        case .idle: return "mic.fill"
        }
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
            // Acima da tab bar / composer inferior.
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
        if voice.phase == .listening {
            voice.stopListening(clearTranscript: false)
        }
    }
}

/// Tela cheia imersiva do Modo de Voz.
private struct VoiceFullscreenView: View {
    @ObservedObject var voice: VoiceEngine
    let onClose: () -> Void
    let onOpenChat: () -> Void

    var body: some View {
        ZStack {
            ZerithPalette.obsidian.opacity(0.97).ignoresSafeArea()

            VStack(spacing: 0) {
                // Topo
                HStack {
                    Button(action: onOpenChat) {
                        HStack(spacing: 6) {
                            Image(systemName: "bubble.left.and.text.bubble.right")
                                .font(.system(size: 13, weight: .semibold))
                            Text("Ver conversa")
                                .font(.system(size: 13, weight: .semibold))
                        }
                        .foregroundColor(ZerithPalette.labelPrimary)
                        .padding(.horizontal, 12)
                        .padding(.vertical, 8)
                        .background(Capsule().fill(Color.white.opacity(0.08)))
                        .overlay(Capsule().stroke(Color.white.opacity(0.12), lineWidth: 1))
                    }
                    .buttonStyle(.plain)

                    Spacer()

                    Text("Zerith Voz")
                        .font(.system(size: 14, weight: .semibold))
                        .foregroundColor(ZerithPalette.labelSecondary)

                    Spacer()

                    Button(action: onClose) {
                        Image(systemName: "xmark")
                            .font(.system(size: 14, weight: .semibold))
                            .foregroundColor(ZerithPalette.labelPrimary)
                            .frame(width: 34, height: 34)
                            .background(Circle().fill(Color.white.opacity(0.08)))
                            .overlay(Circle().stroke(Color.white.opacity(0.12), lineWidth: 1))
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel("Fechar modo de voz")
                }
                .padding(.horizontal, 20)
                .padding(.top, 16)

                Spacer()

                // Orb central reativo
                Button {
                    handlePrimaryOrbTap()
                } label: {
                    FluidVoiceOrb(phase: voice.phase, level: voice.audioLevel, size: 210)
                        .frame(width: 240, height: 240)
                }
                .buttonStyle(.plain)
                .accessibilityLabel(voice.statusText)

                // Status + legenda viva
                VStack(spacing: 12) {
                    Text(voice.statusText)
                        .font(.system(size: 15, weight: .semibold))
                        .foregroundColor(statusColor)

                    if let err = voice.errorMessage, !err.isEmpty {
                        Text(err)
                            .font(.system(size: 14))
                            .foregroundColor(Color(red: 1.0, green: 0.54, blue: 0.54))
                            .multilineTextAlignment(.center)
                            .padding(.horizontal, 28)
                    } else if voice.phase == .listening || voice.phase == .thinking || voice.phase == .acting {
                        Text(voice.transcript.isEmpty ? "Ex.: \"grave a ONT disponível para Amauri\"" : voice.transcript)
                            .font(.system(size: 18, weight: .medium))
                            .foregroundColor(voice.transcript.isEmpty ? ZerithPalette.labelSecondary.opacity(0.75) : .white)
                            .multilineTextAlignment(.center)
                            .lineLimit(4)
                            .padding(.horizontal, 28)
                    } else if !voice.spokenCaption.isEmpty {
                        Text(voice.spokenCaption)
                            .font(.system(size: 16, weight: .regular))
                            .foregroundColor(ZerithPalette.labelPrimary.opacity(0.92))
                            .multilineTextAlignment(.center)
                            .lineLimit(5)
                            .padding(.horizontal, 28)
                    } else {
                        Text("Fale naturalmente — suas ações usam a memória e as ferramentas do Zerith.")
                            .font(.system(size: 14))
                            .foregroundColor(ZerithPalette.labelSecondary)
                            .multilineTextAlignment(.center)
                            .padding(.horizontal, 36)
                    }
                }
                .frame(minHeight: 112)
                .padding(.top, 22)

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
                                    .background(RoundedRectangle(cornerRadius: 12, style: .continuous).fill(Color.white.opacity(0.1)))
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
                        RoundedRectangle(cornerRadius: 16, style: .continuous)
                            .fill(Color.white.opacity(0.06))
                            .overlay(
                                RoundedRectangle(cornerRadius: 16, style: .continuous)
                                    .stroke(Color(red: 0.91, green: 0.68, blue: 0.25).opacity(0.45), lineWidth: 1)
                            )
                    )
                    .padding(.horizontal, 22)
                    .padding(.top, 12)
                }

                Spacer()

                // Barra de ações inferior
                HStack(spacing: 28) {
                    Button {
                        voice.toggleMute()
                    } label: {
                        Image(systemName: voice.isMuted ? "speaker.slash.fill" : "speaker.wave.2.fill")
                            .font(.system(size: 18, weight: .semibold))
                            .foregroundColor(voice.isMuted ? Color(red: 1.0, green: 0.54, blue: 0.54) : .white)
                            .frame(width: 54, height: 54)
                            .background(Circle().fill(Color.white.opacity(0.09)))
                            .overlay(Circle().stroke(Color.white.opacity(0.12), lineWidth: 1))
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel(voice.isMuted ? "Ativar voz" : "Silenciar voz")

                    Button {
                        handlePrimaryOrbTap()
                    } label: {
                        Image(systemName: primaryButtonIcon)
                            .font(.system(size: 24, weight: .semibold))
                            .foregroundColor(.black)
                            .frame(width: 68, height: 68)
                            .background(Circle().fill(Color.white))
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel(primaryButtonLabel)

                    Button {
                        voice.interrupt()
                    } label: {
                        Image(systemName: "stop.fill")
                            .font(.system(size: 17, weight: .semibold))
                            .foregroundColor(.white)
                            .frame(width: 54, height: 54)
                            .background(Circle().fill(Color.white.opacity(0.09)))
                            .overlay(Circle().stroke(Color.white.opacity(0.12), lineWidth: 1))
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel("Parar")
                }
                .padding(.bottom, 34)
            }
        }
    }

    private func handlePrimaryOrbTap() {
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
            voice.interrupt()
        case .approval:
            break
        case .idle, .error:
            voice.startListening()
        }
    }

    private var primaryButtonIcon: String {
        switch voice.phase {
        case .listening: return "arrow.up"
        case .speaking, .thinking, .acting: return "mic.fill"
        default: return "mic.fill"
        }
    }

    private var primaryButtonLabel: String {
        switch voice.phase {
        case .listening: return "Enviar agora"
        case .speaking: return "Interromper e falar"
        case .thinking, .acting: return "Cancelar"
        default: return "Falar"
        }
    }

    private var statusColor: Color {
        switch voice.phase {
        case .approval: return Color(red: 0.95, green: 0.75, blue: 0.42)
        case .error: return Color(red: 1.0, green: 0.54, blue: 0.54)
        case .listening, .speaking: return .white
        default: return ZerithPalette.labelSecondary
        }
    }
}

/// Orb líquido monocromático/perolado renderizado em `Canvas` + `TimelineView`
/// (zero dependências e zero risco de compilação de shaders externos no CI).
struct FluidVoiceOrb: View {
    let phase: VoicePhase
    let level: Double
    let size: CGFloat

    var body: some View {
        TimelineView(.animation) { timeline in
            let t = timeline.date.timeIntervalSinceReferenceDate
            Canvas { context, canvasSize in
                let center = CGPoint(x: canvasSize.width / 2, y: canvasSize.height / 2)
                let baseRadius = min(canvasSize.width, canvasSize.height) * 0.41
                let energy = max(0, min(1, level))
                let pulseSpeed = phase == .listening || phase == .speaking ? 3.2 : (phase == .thinking || phase == .acting ? 2.1 : 1.0)
                let breath = 1.0 + 0.03 * sin(t * pulseSpeed) + energy * 0.14
                let r = baseRadius * breath

                let accentColor = orbAccentColor

                // Halo difuso externo discreto
                let haloRect = CGRect(x: center.x - r * 1.45, y: center.y - r * 1.45, width: r * 2.9, height: r * 2.9)
                context.fill(
                    Path(ellipseIn: haloRect),
                    with: .radialGradient(
                        Gradient(colors: [
                            accentColor.opacity(phase == .idle ? 0.10 : 0.22 + energy * 0.18),
                            accentColor.opacity(0.0)
                        ]),
                        center: center,
                        startRadius: r * 0.55,
                        endRadius: r * 1.45
                    )
                )

                // Corpo fluido interno (3 lóbulos orbitando dentro da esfera)
                let orbRect = CGRect(x: center.x - r, y: center.y - r, width: r * 2, height: r * 2)
                let spherePath = Path(ellipseIn: orbRect)
                context.saveGState()
                context.clip(to: spherePath)

                context.fill(
                    spherePath,
                    with: .radialGradient(
                        Gradient(colors: coreGradientColors),
                        center: CGPoint(x: center.x - r * 0.25, y: center.y - r * 0.28),
                        startRadius: r * 0.05,
                        endRadius: r * 1.15
                    )
                )

                for i in 0..<3 {
                    let phaseAngle = t * (0.9 + Double(i) * 0.42) * (phase == .acting ? 1.8 : 1.0) + Double(i) * 2.1
                    let orbit = r * (0.20 + energy * 0.16)
                    let bx = center.x + cos(phaseAngle) * orbit
                    let by = center.y + sin(phaseAngle * 1.18) * orbit
                    let br = r * (0.58 + 0.12 * sin(t * 1.7 + Double(i)) + energy * 0.10)
                    let blobRect = CGRect(x: bx - br, y: by - br, width: br * 2, height: br * 2)
                    context.fill(
                        Path(ellipseIn: blobRect),
                        with: .radialGradient(
                            Gradient(colors: [
                                accentColor.opacity(0.32 + energy * 0.22),
                                accentColor.opacity(0.0)
                            ]),
                            center: CGPoint(x: bx, y: by),
                            startRadius: 0,
                            endRadius: br
                        )
                    )
                }
                context.restoreGState()

                // Borda vítrea fina
                context.stroke(
                    spherePath,
                    with: .color(accentColor.opacity(phase == .idle ? 0.28 : 0.65)),
                    lineWidth: max(1, size * 0.012)
                )

                // Arco orbital quando pensando/executando
                if phase == .thinking || phase == .acting {
                    let startDeg = (t * (phase == .acting ? 240 : 150)).truncatingRemainder(dividingBy: 360)
                    var arc = Path()
                    arc.addArc(
                        center: center,
                        radius: r * 1.12,
                        startAngle: .degrees(startDeg),
                        endAngle: .degrees(startDeg + 95),
                        clockwise: false
                    )
                    context.stroke(
                        arc,
                        with: .color(Color.white.opacity(0.85)),
                        style: StrokeStyle(lineWidth: max(1.5, size * 0.018), lineCap: .round)
                    )
                }
            }
        }
    }

    private var orbAccentColor: Color {
        switch phase {
        case .approval: return Color(red: 0.95, green: 0.75, blue: 0.42)
        case .error: return Color(red: 1.0, green: 0.48, blue: 0.48)
        default: return .white
        }
    }

    private var coreGradientColors: [Color] {
        switch phase {
        case .listening, .speaking:
            return [
                Color.white,
                Color(red: 0.85, green: 0.87, blue: 0.91),
                Color(red: 0.28, green: 0.30, blue: 0.35),
            ]
        case .approval:
            return [
                Color(red: 0.98, green: 0.88, blue: 0.62),
                Color(red: 0.56, green: 0.42, blue: 0.16),
                Color(red: 0.14, green: 0.12, blue: 0.10),
            ]
        case .error:
            return [
                Color(red: 1.0, green: 0.62, blue: 0.62),
                Color(red: 0.48, green: 0.18, blue: 0.18),
                Color(red: 0.12, green: 0.09, blue: 0.10),
            ]
        default:
            return [
                Color(red: 0.78, green: 0.80, blue: 0.85),
                Color(red: 0.22, green: 0.24, blue: 0.29),
                Color(red: 0.07, green: 0.08, blue: 0.10),
            ]
        }
    }
}
