import SwiftTerm
import SwiftUI
import UIKit

/// Pedido para abrir uma saída de comando/log em emulador de terminal ANSI nativo.
struct TerminalViewRequest: Identifiable {
    let id = UUID()
    let title: String
    let content: String
}

/// Viewer read-only de terminal VT100/Xterm (`SwiftTerm`) com suporte a cores ANSI,
/// zoom de fonte (`-`/`+`) e cópia com 1 toque. Ideal para saídas de OLT/MikroTik/SSH.
struct NativeTerminalView: View {
    let request: TerminalViewRequest
    let onClose: () -> Void

    @State private var fontSize: CGFloat = 11.5
    @State private var copied = false

    var body: some View {
        ZStack {
            ZerithPalette.obsidian.ignoresSafeArea()

            VStack(spacing: 0) {
                HStack(spacing: 10) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(request.title.isEmpty ? "Terminal" : request.title)
                            .font(.system(size: 14, weight: .semibold))
                            .foregroundColor(ZerithPalette.labelPrimary)
                            .lineLimit(1)
                        Text("Saída ANSI · \(Int(fontSize.rounded())) pt")
                            .font(.system(size: 11, design: .monospaced))
                            .foregroundColor(ZerithPalette.labelSecondary)
                    }

                    Spacer()

                    Button {
                        fontSize = max(9.0, fontSize - 1.0)
                    } label: {
                        Image(systemName: "minus.magnifyingglass")
                            .font(.system(size: 13.5, weight: .semibold))
                            .foregroundColor(.white)
                            .frame(width: 32, height: 32)
                            .background(Circle().fill(Color.white.opacity(0.08)))
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel("Diminuir fonte")

                    Button {
                        fontSize = min(18.0, fontSize + 1.0)
                    } label: {
                        Image(systemName: "plus.magnifyingglass")
                            .font(.system(size: 13.5, weight: .semibold))
                            .foregroundColor(.white)
                            .frame(width: 32, height: 32)
                            .background(Circle().fill(Color.white.opacity(0.08)))
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel("Aumentar fonte")

                    Button {
                        UIPasteboard.general.string = request.content
                        UIImpactFeedbackGenerator(style: .light).impactOccurred()
                        copied = true
                        DispatchQueue.main.asyncAfter(deadline: .now() + 1.6) {
                            copied = false
                        }
                    } label: {
                        Image(systemName: copied ? "checkmark" : "doc.on.doc")
                            .font(.system(size: 13.5, weight: .semibold))
                            .foregroundColor(copied ? Color(red: 0.26, green: 0.94, blue: 0.76) : .white)
                            .frame(width: 32, height: 32)
                            .background(Circle().fill(Color.white.opacity(0.08)))
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel("Copiar saída")

                    Button(action: onClose) {
                        Image(systemName: "xmark")
                            .font(.system(size: 13.5, weight: .semibold))
                            .foregroundColor(.white)
                            .frame(width: 32, height: 32)
                            .background(Circle().fill(Color.white.opacity(0.12)))
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel("Fechar terminal")
                }
                .padding(.horizontal, 14)
                .padding(.vertical, 10)
                .background(Color(red: 0.05, green: 0.06, blue: 0.08))
                .overlay(
                    Rectangle()
                        .fill(Color.white.opacity(0.08))
                        .frame(height: 1),
                    alignment: .bottom
                )

                SwiftTermRepresentable(content: request.content, fontSize: fontSize)
                    .background(ZerithPalette.obsidian)
            }
        }
        .preferredColorScheme(.dark)
    }
}

private struct SwiftTermRepresentable: UIViewRepresentable {
    let content: String
    let fontSize: CGFloat

    final class Coordinator {
        var didFeed = false
        var lastFontSize: CGFloat = 0
    }

    func makeCoordinator() -> Coordinator {
        Coordinator()
    }

    func makeUIView(context: Context) -> TerminalView {
        let view = TerminalView(frame: .zero)
        view.backgroundColor = ZerithPalette.obsidianUI
        view.nativeBackgroundColor = ZerithPalette.obsidianUI
        view.nativeForegroundColor = UIColor(red: 0.94, green: 0.95, blue: 0.97, alpha: 1.0)
        view.font = UIFont.monospacedSystemFont(ofSize: fontSize, weight: .regular)
        view.isUserInteractionEnabled = true
        view.isMultipleTouchEnabled = true
        context.coordinator.lastFontSize = fontSize
        return view
    }

    func updateUIView(_ uiView: TerminalView, context: Context) {
        if context.coordinator.lastFontSize != fontSize {
            uiView.font = UIFont.monospacedSystemFont(ofSize: fontSize, weight: .regular)
            context.coordinator.lastFontSize = fontSize
        }
        if !context.coordinator.didFeed {
            context.coordinator.didFeed = true
            let normalized = content
                .replacingOccurrences(of: "\r\n", with: "\n")
                .replacingOccurrences(of: "\n", with: "\r\n")
            DispatchQueue.main.async {
                uiView.feed(text: normalized)
            }
        }
    }
}
