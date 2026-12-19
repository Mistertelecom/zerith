import SwiftUI
import UIKit

/// Seletor nativo de câmera (com fallback para galeria) que devolve um JPEG
/// redimensionado (máx. 1024 px) pronto para envio sob demanda ao Gemini Live.
struct CameraSnapshotPicker: UIViewControllerRepresentable {
    let sourceType: UIImagePickerController.SourceType
    let onPicked: (Data) -> Void
    let onCancel: () -> Void

    static var preferredSourceType: UIImagePickerController.SourceType {
        if UIImagePickerController.isSourceTypeAvailable(.camera) {
            return .camera
        }
        return .photoLibrary
    }

    func makeCoordinator() -> Coordinator {
        Coordinator(onPicked: onPicked, onCancel: onCancel)
    }

    func makeUIViewController(context: Context) -> UIImagePickerController {
        let picker = UIImagePickerController()
        picker.sourceType = UIImagePickerController.isSourceTypeAvailable(sourceType) ? sourceType : .photoLibrary
        picker.allowsEditing = false
        picker.delegate = context.coordinator
        return picker
    }

    func updateUIViewController(_ uiViewController: UIImagePickerController, context: Context) {}

    final class Coordinator: NSObject, UINavigationControllerDelegate, UIImagePickerControllerDelegate {
        private let onPicked: (Data) -> Void
        private let onCancel: () -> Void

        init(onPicked: @escaping (Data) -> Void, onCancel: @escaping () -> Void) {
            self.onPicked = onPicked
            self.onCancel = onCancel
        }

        func imagePickerController(
            _ picker: UIImagePickerController,
            didFinishPickingMediaWithInfo info: [UIImagePickerController.InfoKey: Any]
        ) {
            if let image = info[.originalImage] as? UIImage,
               let data = Self.compress(image: image, maxDimension: 1024, quality: 0.72) {
                onPicked(data)
            } else {
                onCancel()
            }
        }

        func imagePickerControllerDidCancel(_ picker: UIImagePickerController) {
            onCancel()
        }

        private static func compress(image: UIImage, maxDimension: CGFloat, quality: CGFloat) -> Data? {
            let size = image.size
            let longest = max(size.width, size.height, 1)
            let scale = min(1.0, maxDimension / longest)
            let targetSize = CGSize(width: round(size.width * scale), height: round(size.height * scale))
            let format = UIGraphicsImageRendererFormat()
            format.scale = 1.0
            let renderer = UIGraphicsImageRenderer(size: targetSize, format: format)
            let resized = renderer.image { _ in
                image.draw(in: CGRect(origin: .zero, size: targetSize))
            }
            return resized.jpegData(compressionQuality: quality)
        }
    }
}
