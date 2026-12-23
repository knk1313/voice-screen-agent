import AppKit
import ApplicationServices
import AVFAudio
import CoreGraphics

/// エージェントに必要な macOS の許可。
///
/// サーバー（vsa）はこのアプリの子プロセスなので、macOS はアプリを責任のあるプロセスとみなし、許可をアプリに対して確かめる。
/// そのため、ここで確かめる状態とサーバーが見る状態は同じになる。
enum Permission: String, CaseIterable, Identifiable {
    case screenRecording
    case accessibility
    case inputMonitoring
    case microphone

    var id: String { rawValue }

    var title: String {
        switch self {
        case .screenRecording: return "画面収録"
        case .accessibility: return "アクセシビリティ"
        case .inputMonitoring: return "入力監視"
        case .microphone: return "マイク"
        }
    }

    var purpose: String {
        switch self {
        case .screenRecording: return "画面を見るために使う"
        case .accessibility: return "マウスとキーボードを動かし、画面の部品を読むために使う"
        case .inputMonitoring: return "Esc での停止と、あなたの操作に気づくために使う"
        case .microphone: return "聞きっぱなしモードで、話した指示を聞くために使う（使わなければいらない）"
        }
    }

    var isGranted: Bool {
        switch self {
        case .screenRecording: return CGPreflightScreenCaptureAccess()
        case .accessibility: return AXIsProcessTrusted()
        case .inputMonitoring: return CGPreflightListenEventAccess()
        case .microphone: return AVAudioApplication.shared.recordPermission == .granted
        }
    }

    /// macOS の許可の確認を出す。すでに断っていると何も出ないことがあるので、そのときはシステム設定を開く
    func request() {
        switch self {
        case .screenRecording:
            _ = CGRequestScreenCaptureAccess()
        case .accessibility:
            // kAXTrustedCheckOptionPrompt はグローバル変数で Swift 6 では並行性の警告になるため、値を直接書く
            let options = ["AXTrustedCheckOptionPrompt": true] as CFDictionary
            _ = AXIsProcessTrustedWithOptions(options)
        case .inputMonitoring:
            _ = CGRequestListenEventAccess()
        case .microphone:
            // 使う理由の文がないと、macOS がアプリを終わらせる
            guard Bundle.main.object(forInfoDictionaryKey: "NSMicrophoneUsageDescription") != nil else { return }
            AVAudioApplication.requestRecordPermission { _ in }
        }
    }

    /// 「プライバシーとセキュリティ」の該当する画面を開く
    func openSystemSettings() {
        let anchor: String
        switch self {
        case .screenRecording: anchor = "Privacy_ScreenCapture"
        case .accessibility: anchor = "Privacy_Accessibility"
        case .inputMonitoring: anchor = "Privacy_ListenEvent"
        case .microphone: anchor = "Privacy_Microphone"
        }
        guard let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?\(anchor)") else { return }
        NSWorkspace.shared.open(url)
    }
}
