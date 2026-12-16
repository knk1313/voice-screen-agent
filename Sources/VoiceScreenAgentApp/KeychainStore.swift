import Foundation
import Security

/// APIキーをキーチェーンに置く（汎用パスワード）。ファイルにもログにも書かない。
///
/// サービスはバンドルID、アカウントは環境変数の名前（`ANTHROPIC_API_KEY` など）。
enum KeychainStore {
    static let service = "io.github.knk1313.voice-screen-agent"

    private static func baseQuery(account: String) -> [String: Any] {
        [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
        ]
    }

    /// 保存したキーを読む。なければ nil
    static func read(account: String) -> String? {
        var query = baseQuery(account: account)
        query[kSecReturnData as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitOne
        var result: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &result)
        guard status == errSecSuccess, let data = result as? Data else { return nil }
        let value = String(decoding: data, as: UTF8.self)
        return value.isEmpty ? nil : value
    }

    /// キーが保存されているか。中身は読まない
    static func exists(account: String) -> Bool {
        var query = baseQuery(account: account)
        query[kSecReturnAttributes as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitOne
        var result: CFTypeRef?
        return SecItemCopyMatching(query as CFDictionary, &result) == errSecSuccess
    }

    /// キーを保存する（あれば上書きする）。失敗したら理由を返す
    static func save(_ value: String, account: String) -> String? {
        let data = Data(value.utf8)
        let attributes: [String: Any] = [kSecValueData as String: data]
        var status = SecItemUpdate(baseQuery(account: account) as CFDictionary, attributes as CFDictionary)
        if status == errSecItemNotFound {
            var add = baseQuery(account: account)
            add[kSecValueData as String] = data
            add[kSecAttrAccessible as String] = kSecAttrAccessibleWhenUnlocked
            status = SecItemAdd(add as CFDictionary, nil)
        }
        return status == errSecSuccess ? nil : message(for: status)
    }

    /// キーを消す。もともとなければ成功とみなす
    static func delete(account: String) -> String? {
        let status = SecItemDelete(baseQuery(account: account) as CFDictionary)
        return status == errSecSuccess || status == errSecItemNotFound ? nil : message(for: status)
    }

    private static func message(for status: OSStatus) -> String {
        let detail = SecCopyErrorMessageString(status, nil) as String? ?? "\(status)"
        return "キーチェーンを使えませんでした（\(detail)）"
    }
}
