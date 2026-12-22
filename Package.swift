// swift-tools-version: 6.0
import PackageDescription

// メニューバーのアプリ（Swift）。エージェント本体（Rust、crates/）とは別に、同じリポジトリのルートに置く。
let package = Package(
    name: "VoiceScreenAgent",
    platforms: [.macOS(.v14)],
    products: [
        .executable(name: "VoiceScreenAgentApp", targets: ["VoiceScreenAgentApp"]),
        .library(name: "VoiceScreenAgentCore", targets: ["VoiceScreenAgentCore"]),
    ],
    dependencies: [
        // 設定アプリ風のUI部品（別リポジトリ）
        .package(url: "https://github.com/knk1313/mac-settings-ui", from: "0.2.0"),
    ],
    targets: [
        // 設定・APIの呼び出し・状態の移り変わり。UIに依存しない
        .target(name: "VoiceScreenAgentCore"),
        // メニューバーに常駐するアプリ。ローカルAPIのサーバー（vsa serve）を子プロセスとして動かす
        .executableTarget(
            name: "VoiceScreenAgentApp",
            dependencies: ["VoiceScreenAgentCore", .product(name: "MacSettingsUI", package: "mac-settings-ui")]
        ),
        .testTarget(name: "VoiceScreenAgentCoreTests", dependencies: ["VoiceScreenAgentCore"]),
    ],
    // Swift 6 の厳しい並行性の検査を避けるため、言語モードは Swift 5 にする
    swiftLanguageModes: [.v5]
)
