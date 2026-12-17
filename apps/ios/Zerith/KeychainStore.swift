import Foundation
import Security

/// Armazenamento seguro dos segredos do app (deviceToken, gatewayUrl, deviceMeta…).
///
/// - Service fixo `com.zerith.mobile`; a "conta" (`kSecAttrAccount`) é a `key`
///   recebida do JavaScript pelo bridge.
/// - Acessibilidade `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`: o item
///   fica disponível depois do primeiro desbloqueio após o boot e nunca sai
///   deste dispositivo (não entra em backup local/iCloud).
/// - Nada aqui é logado. Os valores são Strings UTF-8.
enum KeychainStore {
    static let service = "com.zerith.mobile"
    private static let label = "Zerith"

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
        return value
    }

    /// Cria ou atualiza o item (update + add em caso de `errSecItemNotFound`).
    static func write(key: String, value: String) throws {
        guard let data = value.data(using: .utf8) else { throw KeychainError.encodingFailed }

        let query = baseQuery(account: key)
        let changes: [String: Any] = [
            kSecValueData as String: data,
            kSecAttrAccessible as String: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        ]

        let updateStatus = SecItemUpdate(query as CFDictionary, changes as CFDictionary)
        if updateStatus == errSecItemNotFound {
            var addQuery = query
            addQuery[kSecValueData as String] = data
            addQuery[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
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
