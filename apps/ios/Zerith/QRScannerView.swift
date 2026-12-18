import AVFoundation
import SwiftUI
import UIKit

/// Leitor de QR Code nativo (AVFoundation), apresentado como `fullScreenCover`
/// pelo `AppShellView` quando o JS chama `scanQR`.
///
/// Fluxo:
/// 1. A permissão de câmera é checada no `viewDidAppear` do controller UIKit.
///    `NSCameraUsageDescription` está no Info.plist; o iOS mostra o prompt do
///    sistema na primeira vez (`notDetermined`).
/// 2. A `AVCaptureSession` é configurada e iniciada numa fila serial própria
///    (`sessionQueue`), nunca na main thread. A `AVCaptureVideoPreviewLayer` é
///    criada/anexada na main.
/// 3. O `AVCaptureMetadataOutput` entrega os QR Codes na main queue; o primeiro
///    texto não vazio vence, a sessão para e o resultado volta ao `AppModel`
///    (`completeScan`), que responde ao bridge e fecha o cover.
/// 4. Negado/restrito/sem câmera (simulador): mostramos uma tela nativa
///    explicativa com "Abrir Ajustes" (quando faz sentido) e "Fechar"; só
///    então o bridge é respondido com `permission_denied`/`unavailable`.
struct QRScannerView: View {
    let onFinish: (ScanOutcome) -> Void

    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var failure: ScanOutcome?
    @State private var scanOffset: CGFloat = -92

    var body: some View {
        ZStack {
            Color.black.ignoresSafeArea()

            if let failure = failure {
                failureView(failure)
            } else {
                ZStack {
                    ScannerPreview(onFinish: handleOutcome)
                        .ignoresSafeArea()
                    scannerOverlay
                }
            }
        }
        .preferredColorScheme(.dark)
    }

    // MARK: - Resultado do controller de câmera

    private func handleOutcome(_ outcome: ScanOutcome) {
        switch outcome {
        case .success(let raw):
            let code = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            if code.isEmpty {
                failure = .failed("Não foi possível ler o QR Code. Tente novamente.")
            } else {
                onFinish(.success(code))
            }
        case .cancelled:
            onFinish(.cancelled)
        case .permissionDenied, .unavailable, .failed:
            failure = outcome
        }
    }

    // MARK: - Overlay da câmera

    private var scannerOverlay: some View {
        GeometryReader { geo in
            let side = min(geo.size.width * 0.66, 280.0)
            let center = CGPoint(x: geo.size.width / 2, y: geo.size.height / 2)
            let hole = CGRect(x: center.x - side / 2, y: center.y - side / 2, width: side, height: side)

            ZStack {
                ScannerHoleShape(hole: hole)
                    .fill(Color.black.opacity(0.5), style: FillStyle(eoFill: true))

                RoundedRectangle(cornerRadius: 30, style: .continuous)
                    .stroke(Color.white.opacity(0.94), lineWidth: 2)
                    .frame(width: side, height: side)
                    .position(center)
                    // Sombra neutra (preta) só para destacar a mira sobre a câmera;
                    // nenhum tint azul/glow decorativo — chrome monocromático.
                    .shadow(color: Color.black.opacity(0.55), radius: 14)

                if !reduceMotion {
                    Rectangle()
                        .fill(
                            LinearGradient(
                                colors: [
                                    Color.clear,
                                    Color.white.opacity(0.92),
                                    Color.clear
                                ],
                                startPoint: .leading,
                                endPoint: .trailing
                            )
                        )
                        .frame(width: side - 56, height: 2)
                        .shadow(color: Color.black.opacity(0.5), radius: 6)
                        .position(x: center.x, y: center.y + scanOffset)
                        .onAppear {
                            scanOffset = -92
                            withAnimation(.easeInOut(duration: 1.9).repeatForever(autoreverses: true)) {
                                scanOffset = 92
                            }
                        }
                }

                VStack(spacing: 0) {
                    HStack(alignment: .top, spacing: 12) {
                        VStack(alignment: .leading, spacing: 5) {
                            Text("Parear com o Zerith")
                                .font(.system(size: 22, weight: .semibold, design: .rounded))
                                .foregroundColor(.white)
                            Text("Aponte a câmera para o QR Code exibido no computador.")
                                .font(.system(size: 13.5))
                                .foregroundColor(Color.white.opacity(0.74))
                                .fixedSize(horizontal: false, vertical: true)
                        }
                        Spacer(minLength: 8)
                        closeButton(action: { onFinish(.cancelled) })
                    }

                    Spacer()

                    Text("A leitura é automática. Você também pode fechar e digitar a URL e o código manualmente.")
                        .font(.system(size: 12.5))
                        .foregroundColor(Color.white.opacity(0.66))
                        .multilineTextAlignment(.center)
                        .lineSpacing(2)
                        .fixedSize(horizontal: false, vertical: true)
                        .padding(.horizontal, 6)
                }
                .padding(.horizontal, 22)
                .padding(.top, 16)
                .padding(.bottom, 22)
            }
        }
        .accessibilityElement(children: .contain)
    }

    private func closeButton(action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: "xmark")
                .font(.system(size: 15, weight: .bold))
                .foregroundColor(.white)
                .frame(width: 40, height: 40)
                .background(Circle().fill(Color.white.opacity(0.14)))
                .overlay(Circle().stroke(Color.white.opacity(0.2), lineWidth: 1))
                .contentShape(Circle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel("Fechar leitor de QR Code")
    }

    // MARK: - Câmera indisponível / permissão negada

    private struct FailureInfo {
        let symbol: String
        let title: String
        let message: String
        let showsSettings: Bool
    }

    private func failureInfo(for outcome: ScanOutcome) -> FailureInfo {
        switch outcome {
        case .permissionDenied:
            return FailureInfo(
                symbol: "camera.fill",
                title: "Permissão de câmera necessária",
                message: "O Zerith usa a câmera apenas para ler o QR Code de pareamento. Ative o acesso em Ajustes › Zerith › Câmera, ou feche e pareie digitando a URL e o código.",
                showsSettings: true
            )
        case .unavailable:
            return FailureInfo(
                symbol: "qrcode.viewfinder",
                title: "Câmera indisponível",
                message: "Não foi possível acessar a câmera neste dispositivo (o simulador não tem câmera). Feche e use o pareamento por URL e código.",
                showsSettings: false
            )
        case .failed(let message):
            return FailureInfo(
                symbol: "exclamationmark.triangle.fill",
                title: "Não foi possível ler o QR Code",
                message: message.isEmpty ? "Tente novamente, aproximando a câmera do código." : message,
                showsSettings: false
            )
        default:
            return FailureInfo(
                symbol: "exclamationmark.triangle.fill",
                title: "Leitura indisponível",
                message: "Feche o leitor e tente novamente.",
                showsSettings: false
            )
        }
    }

    private func failureView(_ outcome: ScanOutcome) -> some View {
        let info = failureInfo(for: outcome)
        return ZStack {
            ZerithPalette.obsidian.ignoresSafeArea()

            VStack(spacing: 16) {
                ZStack {
                    Circle()
                        .fill(Color.white.opacity(0.07))
                        .frame(width: 88, height: 88)
                    Image(systemName: info.symbol)
                        .font(.system(size: 32, weight: .semibold))
                        .foregroundColor(ZerithPalette.labelPrimary)
                }
                .accessibilityHidden(true)

                Text(info.title)
                    .font(.system(size: 21, weight: .semibold, design: .rounded))
                    .foregroundColor(.white)
                    .multilineTextAlignment(.center)

                Text(info.message)
                    .font(.system(size: 14.5))
                    .foregroundColor(ZerithPalette.labelSecondary)
                    .multilineTextAlignment(.center)
                    .lineSpacing(3)
                    .fixedSize(horizontal: false, vertical: true)

                VStack(spacing: 10) {
                    if info.showsSettings {
                        Button(action: openSystemSettings) {
                            Text("Abrir Ajustes")
                                .font(.system(size: 15, weight: .semibold))
                                .foregroundColor(.black)
                                .frame(maxWidth: .infinity)
                                .padding(.vertical, 14)
                                .background(
                                    RoundedRectangle(cornerRadius: 14, style: .continuous)
                                        .fill(Color.white)
                                )
                        }
                        .buttonStyle(.plain)
                        .accessibilityHint("Abre os ajustes do iOS para permitir o uso da câmera")
                    }

                    Button(action: { onFinish(outcome) }) {
                        Text("Fechar")
                            .font(.system(size: 15, weight: .semibold))
                            .foregroundColor(.white)
                            .frame(maxWidth: .infinity)
                            .padding(.vertical, 14)
                            .background(
                                RoundedRectangle(cornerRadius: 14, style: .continuous)
                                    .fill(Color.white.opacity(0.1))
                            )
                            .overlay(
                                RoundedRectangle(cornerRadius: 14, style: .continuous)
                                    .stroke(Color.white.opacity(0.14), lineWidth: 1)
                            )
                    }
                    .buttonStyle(.plain)
                    .accessibilityHint("Fecha o leitor de QR Code e volta ao app")
                }
                .padding(.top, 8)
            }
            .padding(.horizontal, 30)
            .frame(maxWidth: 420)
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }

    private func openSystemSettings() {
        guard let url = URL(string: UIApplication.openSettingsURLString) else { return }
        UIApplication.shared.open(url, options: [:], completionHandler: nil)
    }
}

/// Máscara de escurecimento com um "buraco" arredondado no centro (even-odd).
private struct ScannerHoleShape: Shape {
    let hole: CGRect

    func path(in rect: CGRect) -> Path {
        var path = Path()
        path.addRect(rect)
        path.addRoundedRect(in: hole, cornerSize: CGSize(width: 30, height: 30))
        return path
    }
}

// MARK: - Ponte SwiftUI → UIKit

private struct ScannerPreview: UIViewControllerRepresentable {
    let onFinish: (ScanOutcome) -> Void

    func makeUIViewController(context: Context) -> ScannerViewController {
        return ScannerViewController(onFinish: onFinish)
    }

    func updateUIViewController(_ uiViewController: ScannerViewController, context: Context) {
        // O controller é configurado uma vez; nada a atualizar.
    }
}

/// Controller UIKit que opera a câmera. Toda a configuração e o
/// `startRunning`/`stopRunning` acontecem em `sessionQueue` (fila serial
/// dedicada); UI e callbacks ficam na main.
final class ScannerViewController: UIViewController, AVCaptureMetadataOutputObjectsDelegate {
    private let session = AVCaptureSession()
    private let sessionQueue = DispatchQueue(label: "com.zerith.mobile.camera.session")
    private let onFinish: (ScanOutcome) -> Void

    private var previewLayer: AVCaptureVideoPreviewLayer?
    private var didPrepare = false
    private var didFinish = false

    init(onFinish: @escaping (ScanOutcome) -> Void) {
        self.onFinish = onFinish
        super.init(nibName: nil, bundle: nil)
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = .black
    }

    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        prepareIfNeeded()
    }

    override func viewWillDisappear(_ animated: Bool) {
        super.viewWillDisappear(animated)
        stopSession()
    }

    override func viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        previewLayer?.frame = view.bounds
    }

    // MARK: Permissão / preparação

    private func prepareIfNeeded() {
        guard !didPrepare else { return }
        didPrepare = true

        // No simulador não existe câmera: cai em `.unavailable` e a UI SwiftUI
        // mostra a explicação (sem crash).
        guard let device = AVCaptureDevice.default(for: .video) else {
            finish(.unavailable)
            return
        }

        switch AVCaptureDevice.authorizationStatus(for: .video) {
        case .authorized:
            configureAndStart(with: device)
        case .notDetermined:
            AVCaptureDevice.requestAccess(for: .video) { [weak self] granted in
                DispatchQueue.main.async {
                    guard let self = self else { return }
                    if granted {
                        self.configureAndStart(with: device)
                    } else {
                        self.finish(.permissionDenied)
                    }
                }
            }
        case .denied, .restricted:
            finish(.permissionDenied)
        @unknown default:
            finish(.permissionDenied)
        }
    }

    // MARK: Sessão (sessionQueue)

    private func configureAndStart(with device: AVCaptureDevice) {
        sessionQueue.async { [weak self] in
            guard let self = self else { return }

            self.session.beginConfiguration()
            self.session.sessionPreset = .high

            guard let input = try? AVCaptureDeviceInput(device: device), self.session.canAddInput(input) else {
                self.session.commitConfiguration()
                self.finishFromBackground(.unavailable)
                return
            }
            self.session.addInput(input)

            let output = AVCaptureMetadataOutput()
            guard self.session.canAddOutput(output) else {
                self.session.commitConfiguration()
                self.finishFromBackground(.unavailable)
                return
            }
            self.session.addOutput(output)
            // Callback de leitura na main queue (o delegate abaixo é chamado lá).
            output.setMetadataObjectsDelegate(self, queue: .main)

            guard output.availableMetadataObjectTypes.contains(.qr) else {
                self.session.commitConfiguration()
                self.finishFromBackground(.unavailable)
                return
            }
            output.metadataObjectTypes = [.qr]
            self.session.commitConfiguration()

            if !self.session.isRunning {
                // startRunning é bloqueante: por isso roda nesta fila, nunca na main.
                self.session.startRunning()
            }

            DispatchQueue.main.async { [weak self] in
                guard let self = self, self.previewLayer == nil else { return }
                let layer = AVCaptureVideoPreviewLayer(session: self.session)
                layer.videoGravity = .resizeAspectFill
                layer.frame = self.view.bounds
                self.view.layer.insertSublayer(layer, at: 0)
                self.previewLayer = layer
            }
        }
    }

    private func stopSession() {
        sessionQueue.async { [weak self] in
            guard let self = self else { return }
            if self.session.isRunning {
                self.session.stopRunning()
            }
        }
    }

    // MARK: Resultado

    /// Sempre entrega o resultado na main e no máximo uma vez.
    private func finish(_ outcome: ScanOutcome) {
        if Thread.isMainThread {
            guard !didFinish else { return }
            didFinish = true
            stopSession()
            if case .success = outcome {
                let generator = UINotificationFeedbackGenerator()
                generator.prepare()
                generator.notificationOccurred(.success)
            }
            onFinish(outcome)
        } else {
            DispatchQueue.main.async { [weak self] in
                self?.finish(outcome)
            }
        }
    }

    /// Usado pelas falhas de configuração que acontecem na `sessionQueue`:
    /// sempre volta para a main antes de tocar em estado/UI.
    private func finishFromBackground(_ outcome: ScanOutcome) {
        DispatchQueue.main.async { [weak self] in
            self?.finish(outcome)
        }
    }

    // MARK: AVCaptureMetadataOutputObjectsDelegate

    func metadataOutput(_ output: AVCaptureMetadataOutput, didOutput metadataObjects: [AVMetadataObject], from connection: AVCaptureConnection) {
        guard !didFinish else { return }
        for object in metadataObjects {
            guard let readable = object as? AVMetadataMachineReadableCodeObject,
                  readable.type == .qr,
                  let value = readable.stringValue,
                  !value.isEmpty else {
                continue
            }
            finish(.success(value))
            return
        }
    }
}
