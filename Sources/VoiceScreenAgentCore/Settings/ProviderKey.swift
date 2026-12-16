import Foundation

/// モデルの指定と、それが使うAPIキーの環境変数の名前の対応。
///
/// 名前は Rust 側（crates/models の `required_key_env`）と同じにする。サーバーには、この名前をキーにしたJSONを
/// 標準入力で1行渡す。
public enum ProviderKey {
    /// アプリの設定画面でキーを保存できる環境変数の名前
    public static let allNames = ["ANTHROPIC_API_KEY", "OPENAI_API_KEY", "OPENROUTER_API_KEY"]

    /// `vendor:model` の提供元（小文字）
    public static func vendor(of spec: String) -> String {
        let trimmed = spec.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let colon = trimmed.firstIndex(of: ":") else { return trimmed.lowercased() }
        return trimmed[..<colon].trimmingCharacters(in: .whitespaces).lowercased()
    }

    /// モデルの指定が必要とするAPIキーの環境変数の名前。ローカルのモデルなど、キーがいらなければ nil
    public static func envName(for spec: String) -> String? {
        let trimmed = spec.trimmingCharacters(in: .whitespacesAndNewlines)
        switch vendor(of: trimmed) {
        case "anthropic": return "ANTHROPIC_API_KEY"
        case "openai": return "OPENAI_API_KEY"
        case "openrouter": return "OPENROUTER_API_KEY"
        case "groq": return "GROQ_API_KEY"
        case "structured":
            // structured:<モデルの指定> は、中のモデルのキーを使う
            guard let colon = trimmed.firstIndex(of: ":") else { return nil }
            return envName(for: String(trimmed[trimmed.index(after: colon)...]))
        default: return nil
        }
    }

    /// サーバーの標準入力に書く1行（`{"ANTHROPIC_API_KEY":"..."}` と改行）。キーがなければ `{}` を書く
    public static func stdinLine(keys: [String: String]) -> Data {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys, .withoutEscapingSlashes]
        var data = (try? encoder.encode(keys)) ?? Data("{}".utf8)
        data.append(0x0A)
        return data
    }
}
