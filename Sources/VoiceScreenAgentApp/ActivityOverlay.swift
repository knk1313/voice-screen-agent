import AppKit
import SwiftUI
import VoiceScreenAgentCore

/// 「作業中」の表示（画面上部のピルとポインタの横のラベル）をまとめて動かす。
///
/// 状態の `activity` を `ActivitySchedule` に渡し、出す速さ（文ごとに少なくとも0.4秒、結果を見せる時間、秒読み）を
/// 決めてから、ピルとラベルに同じものを出す。どちらの窓もクリックを通し、キーウィンドウにならず、
/// 画面の取得から外す（`OverlayPanel`）
@MainActor
final class ActivityOverlayController {
    private var schedule = ActivitySchedule()
    private var settings: ActivityDisplaySettings
    private var timer: Timer?
    private let pill = ActivityPillController()
    private let cursor = CursorCompanionController()

    init(settings: ActivityDisplaySettings) {
        self.settings = settings
    }

    /// 状態が変わったときに呼ぶ
    func update(_ activity: Activity?) {
        let now = Self.now()
        schedule.receive(activity, now: now)
        render(now: now)
    }

    /// 設定（ピルとラベルを出すか）が変わったときに呼ぶ
    func apply(_ newSettings: ActivityDisplaySettings) {
        settings = newSettings
        render(now: Self.now())
    }

    private func render(now: TimeInterval) {
        schedule.advance(now: now)
        let display = schedule.display(now: now)
        pill.show(settings.showsPill ? display : nil)
        cursor.show(settings.showsCursorLabel ? display : nil)
        scheduleWake(now: now)
    }

    /// 次に表示を進める時刻（待たせている文、結果を畳む時刻、秒読みの次の秒）に起こす
    private func scheduleWake(now: TimeInterval) {
        timer?.invalidate()
        timer = nil
        guard let wake = schedule.nextWake(now: now) else { return }
        let delay = max(0.02, wake - now)
        let next = Timer(timeInterval: delay, repeats: false) { [weak self] _ in
            MainActor.assumeIsolated {
                self?.render(now: Self.now())
            }
        }
        // メニューの操作中なども止まらないように、common のモードで回す
        RunLoop.main.add(next, forMode: .common)
        timer = next
    }

    /// 単調に増える時刻（秒）
    private static func now() -> TimeInterval {
        ProcessInfo.processInfo.systemUptime
    }
}

/// 「作業中」の表示の窓。前面のアプリを切り替えず、キーウィンドウにもメインウィンドウにもならず、クリックを通す。
/// すべてのスペースとフルスクリーンのアプリの上に出し、Mission Control とウィンドウの切り替えには出さない。
///
/// `sharingType = .none` で画面の取得から外すよう求める。ただし macOS 15.4 以降の ScreenCaptureKit はこれを守らない。
/// エージェントのスクリーンショットから外すのは、サーバーの content filter（`--protect-pid` のプロセスのウィンドウを除く）である
final class OverlayPanel: NSPanel {
    override var canBecomeKey: Bool { false }
    override var canBecomeMain: Bool { false }

    /// 画面の端でも位置をずらさない（ポインタに付いて画面の外にはみ出すことがある）
    override func constrainFrameRect(_ frameRect: NSRect, to screen: NSScreen?) -> NSRect {
        frameRect
    }

    static func make(size: CGSize, level: NSWindow.Level) -> OverlayPanel {
        let panel = OverlayPanel(
            contentRect: NSRect(origin: .zero, size: size),
            styleMask: [.borderless, .nonactivatingPanel],
            backing: .buffered,
            defer: false
        )
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = false
        panel.ignoresMouseEvents = true
        panel.level = level
        panel.collectionBehavior = [.canJoinAllSpaces, .stationary, .fullScreenAuxiliary, .ignoresCycle]
        panel.hidesOnDeactivate = false
        panel.isReleasedWhenClosed = false
        panel.isExcludedFromWindowsMenu = true
        panel.becomesKeyOnlyIfNeeded = true
        panel.animationBehavior = .none
        panel.sharingType = .none
        return panel
    }
}

/// 表示の種類ごとの色。ピルの印とポインタの輪・点で使う
enum ActivityPalette {
    static func tint(_ kind: ActivityKind) -> Color {
        switch kind {
        case .working: return Color(nsColor: .controlAccentColor)
        case .waiting, .stopped, .unverified: return Color.white.opacity(0.7)
        case .countdown, .failed: return Color(nsColor: .systemOrange)
        case .done: return Color(nsColor: .systemGreen)
        case .asked: return Color(nsColor: .systemBlue)
        }
    }
}
