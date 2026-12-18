import Foundation
import Security

/// Armazenamento seguro dos segredos do app (deviceToken, gatewayUrl, deviceMeta…).
///
/// - Service fixo `com.zerith.mobile`; a "conta" (`kSecAttrAccount`) é a `key`
///   recebida do JavaScript pelo bridge.
/// - Acessibilidade **`kSecAttrAccessibleWhenUnlockedThisDeviceOnly`**: o item
///   só pode ser lido com o aparelho desbloqueado e nunca sai deste dispositivo
///   (não entra em backup local/iCloud). O app não roda turnos nem sincroniza
///   em background — ao voltar do background o aparelho já está desbloqueado e
///   a leitura do Keychain funciona —, então não há motivo para a acessibilidade
///   mais permissiva (que permitiria acesso com o aparelho bloqueado).
/// - Itens gravados por versões anteriores são migrados de forma best-effort
///   para `WhenUnlockedThisDeviceOnly` no primeiro `read` bem-sucedido e em
///   todo `write` (se o sistema recusar a atualização do atributo, a leitura
///   continua válida; o próximo `setSecret` regrava com a acessibilidade nova).
/// - Nada aqui é logado. Os valores são Strings UTF-8.
enum KeychainStore {
    static let service = "com.zerith.mobile"
    private static let label = "Zerith"
    private static let accessible = kSecAttrAccessibleWhenUnlockedThisDeviceOnly

    private static func baseQuery(account: String) -> [String: Any] {
        return [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account
        ]
    }

    /// Devolve `nil` quando o item não existe (não é erro).
    static func read(key: String) throws -> String? {
        var query = baseQuery(account: key)
        query[kSecReturnData as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitOne

        var item: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &item)
        if status == errSecItemNotFound { return nil }
        guard status == errSecSuccess else { throw KeychainError.unexpectedStatus(status) }
        guard let data = item as? Data, let value = String(data: data, encoding: .utf8) else {
            throw KeychainError.decodingFailed
        }

        // Migração silenciosa: itens criados por versões antigas (acessibilidade
        // mais permissiva) passam a exigir o aparelho desbloqueado já no
        // primeiro acesso. Falha aqui não invalida a leitura.
        let hardening: [String: Any] = [kSecAttrAccessible as String: accessible]
        _ = SecItemUpdate(baseQuery(account: key) as CFDictionary, hardening as CFDictionary)

        return value
    }

    /// Cria ou atualiza o item (update + add em caso de `errSecItemNotFound`),
    /// sempre com `kSecAttrAccessibleWhenUnlockedThisDeviceOnly`.
    static func write(key: String, value: String) throws {
        guard let data = value.data(using: .utf8) else { throw KeychainError.encodingFailed }

        let query = baseQuery(account: key)
        let changes: [String: Any] = [
            kSecValueData as String: data,
            kSecAttrAccessible as String: accessible
        ]

        let updateStatus = SecItemUpdate(query as CFDictionary, changes as CFDictionary)
        if updateStatus == errSecItemNotFound {
            var addQuery = query
            addQuery[kSecValueData as String] = data
            addQuery[kSecAttrAccessible as String] = accessible
            addQuery[kSecAttrLabel as String] = label
            addQuery[kSecAttrDescription as String] = "Segredo do app Zerith"
            let addStatus = SecItemAdd(addQuery as CFDictionary, nil)
            guard addStatus == errSecSuccess else { throw KeychainError.unexpectedStatus(addStatus) }
        } else if updateStatus != errSecSuccess {
            throw KeychainError.unexpectedStatus(updateStatus)
        }
    }

    /// Idempotente: apagar um item que não existe é sucesso.
    static func delete(key: String) throws {
        let status = SecItemDelete(baseQuery(account: key) as CFDictionary)
        guard status == errSecSuccess || status == errSecItemNotFound else {
            throw KeychainError.unexpectedStatus(status)
        }
    }
}

enum KeychainError: Error {
    case unexpectedStatus(OSStatus)
    case encodingFailed
    case decodingFailed
}
