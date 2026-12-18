import Foundation
import WebKit

/// Serve o bundle web embutido em `Zerith.app/Web/` por um esquema próprio
/// (`zerithapp://localhost/...`).
///
/// ## Por que não `loadFileURL(_:allowingReadAccessTo:)`?
///
/// O bundle do Vite é ESM: `<script type="module" crossorigin src="./assets/index-*.js">`
/// com imports relativos entre chunks. O WKWebView **não executa** module
/// scripts carregados de `file://` (origem opaca): o fetch do módulo falha e a
/// tela fica em branco, mesmo com `allowingReadAccessTo` cobrindo a pasta Web.
/// Servir os mesmos arquivos por `WKURLSchemeHandler` dá ao bundle uma origem
/// própria (`zerithapp://localhost`), na qual os módulos executam, localStorage
/// funciona e o `fetch`/SSE para o gateway HTTPS continua sujeito apenas ao CORS
/// do servidor (o gateway responde `Access-Control-Allow-Origin: *`). É a mesma
/// abordagem do Capacitor (`capacitor://localhost`). O bundle continua 100%
/// embutido no app: nenhum servidor local é iniciado.
///
/// ## Segurança
///
/// - Só atende URLs `zerithapp://localhost/...`; qualquer outro host/esquema → 404.
/// - Mapeia o path para dentro de `rootDirectory` (a pasta `Web/` do bundle),
///   decodifica percent-encoding e rejeita `..`, `.`, NUL, `\` e symlinks que
///   escapem da raiz (checagem de prefixo no caminho resolvido).
/// - Só faz leitura de arquivos; nenhum acesso à rede, nenhum acesso a arquivos
///   fora de `Web/`. O JavaScript da página não consegue ler nada além do bundle
///   (não há `allowFileAccessFromFileURLs`/`allowUniversalAccessFromFileURLs`).
/// - MIME types explícitos (module scripts exigem MIME JavaScript; CSS, fontes,
///   imagens e manifest idem) + `X-Content-Type-Options: nosniff`.
///
/// As respostas são entregues de forma síncrona em `start` (arquivos pequenos,
/// já no bundle local); `stop` não tem trabalho assíncrono para cancelar.
final class BundleSchemeHandler: NSObject, WKURLSchemeHandler {
    static let scheme = "zerithapp"
    static let host = "localhost"

    private let rootDirectory: URL
    private let resolvedRootPath: String

    init(rootDirectory: URL) {
        let standardized = rootDirectory.standardizedFileURL
        self.rootDirectory = standardized
        self.resolvedRootPath = standardized.resolvingSymlinksInPath().path
        super.init()
    }

    // MARK: - WKURLSchemeHandler

    func webView(_ webView: WKWebView, start urlSchemeTask: WKURLSchemeTask) {
        guard let url = urlSchemeTask.request.url, let fileURL = resolveFileURL(for: url) else {
            urlSchemeTask.didFailWithError(BundleSchemeError.notFound)
            return
        }
        guard let data = try? Data(contentsOf: fileURL, options: [.mappedIfSafe]) else {
            urlSchemeTask.didFailWithError(BundleSchemeError.notFound)
            return
        }

        let mimeType = BundleSchemeHandler.mimeType(forExtension: fileURL.pathExtension)
        var headers: [String: String] = [
            "Content-Type": BundleSchemeHandler.contentType(forMIMEType: mimeType),
            "Content-Length": String(data.count),
            "Cache-Control": "no-cache",
            "X-Content-Type-Options": "nosniff",
            "Referrer-Policy": "no-referrer"
        ]
        if mimeType == "text/html" {
            headers["Content-Security-Policy"] =
                "default-src 'self' zerithapp://localhost; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; media-src 'self' blob:; connect-src 'self' https: http://localhost:* http://127.0.0.1:* http://10.* http://192.168.* http://172.* http://*.local:* http://*.local; worker-src 'self' blob:; manifest-src 'self'; object-src 'none'; base-uri 'self'; form-action 'none'; frame-ancestors 'none'"
        }
        guard let response = HTTPURLResponse(url: url, statusCode: 200, httpVersion: nil, headerFields: headers) else {
            urlSchemeTask.didFailWithError(BundleSchemeError.invalidResponse)
            return
        }

        urlSchemeTask.didReceive(response)
        urlSchemeTask.didReceive(data)
        urlSchemeTask.didFinish()
    }

    func webView(_ webView: WKWebView, stop urlSchemeTask: WKURLSchemeTask) {
        // Respostas síncronas: quando `stop` é chamado, a tarefa já terminou ou
        // nunca chegou a ser iniciada. Nada pendente para cancelar.
    }

    // MARK: - Resolução segura de caminho

    /// Converte `zerithapp://localhost/assets/app.js` em `.../Web/assets/app.js`.
    /// Devolve `nil` para qualquer caminho inválido ou fora da pasta Web.
    private func resolveFileURL(for url: URL) -> URL? {
        guard url.scheme?.lowercased() == BundleSchemeHandler.scheme else { return nil }
        guard let host = url.host?.lowercased(), host == BundleSchemeHandler.host || host == "app" else { return nil }

        // `url.path` pode conter percent-encoding; decodificamos para validar
        // inclusive `%2e%2e` (..) e `%2f` (/) escondidos.
        guard let decodedPath = url.path.removingPercentEncoding else { return nil }
        if decodedPath.contains("\0") || decodedPath.contains("\\") { return nil }

        var relativePath = decodedPath
        if relativePath.isEmpty || relativePath == "/" {
            relativePath = "/index.html"
        }
        let parts = relativePath.split(separator: "/", omittingEmptySubsequences: true).map(String.init)
        guard !parts.isEmpty else { return nil }
        if parts.contains(where: { $0 == ".." || $0 == "." }) { return nil }

        let candidate = rootDirectory.appendingPathComponent(parts.joined(separator: "/")).standardizedFileURL
        let resolved = candidate.resolvingSymlinksInPath()
        let rootPrefix = resolvedRootPath.hasSuffix("/") ? resolvedRootPath : resolvedRootPath + "/"
        guard resolved.path.hasPrefix(rootPrefix) else { return nil }

        var isDirectory: ObjCBool = false
        guard FileManager.default.fileExists(atPath: resolved.path, isDirectory: &isDirectory), !isDirectory.boolValue else {
            return nil
        }
        return resolved
    }

    // MARK: - MIME types

    private static func mimeType(forExtension pathExtension: String) -> String {
        let ext = pathExtension.lowercased()
        if ext.isEmpty { return "application/octet-stream" }
        return mimeTypes[ext] ?? "application/octet-stream"
    }

    private static func contentType(forMIMEType mimeType: String) -> String {
        if mimeType.hasPrefix("text/") || mimeType == "application/json" || mimeType == "application/manifest+json" || mimeType == "image/svg+xml" {
            return mimeType + "; charset=utf-8"
        }
        return mimeType
    }

    private static let mimeTypes: [String: String] = [
        "html": "text/html",
        "htm": "text/html",
        "js": "text/javascript",
        "mjs": "text/javascript",
        "css": "text/css",
        "json": "application/json",
        "map": "application/json",
        "webmanifest": "application/manifest+json",
        "svg": "image/svg+xml",
        "png": "image/png",
        "jpg": "image/jpeg",
        "jpeg": "image/jpeg",
        "gif": "image/gif",
        "webp": "image/webp",
        "avif": "image/avif",
        "ico": "image/x-icon",
        "woff": "font/woff",
        "woff2": "font/woff2",
        "ttf": "font/ttf",
        "otf": "font/otf",
        "eot": "application/vnd.ms-fontobject",
        "wasm": "application/wasm",
        "txt": "text/plain",
        "xml": "application/xml",
        "mp3": "audio/mpeg",
        "wav": "audio/wav",
        "m4a": "audio/mp4",
        "ogg": "audio/ogg",
        "mp4": "video/mp4",
        "webm": "video/webm",
        "mov": "video/quicktime"
    ]
}

private enum BundleSchemeError: LocalizedError {
    case notFound
    case invalidResponse

    var errorDescription: String? {
        switch self {
        case .notFound:
            return "Recurso do bundle web não encontrado."
        case .invalidResponse:
            return "Não foi possível montar a resposta do recurso web."
        }
    }
}
