import AppKit
import SwiftUI
import VoiceScreenAgentCore

/// 画面上部に浮かぶ「作業中」のピル。
///
/// ポインタのある画面の横の中央、メニューバーのすぐ下（8ポイントあける）に置く、黒いカプセル。ノッチには触れず、
/// ノッチのある画面でもない画面でも同じ見た目にする。大きさは出している間ずっと同じ（幅400、高さ30）。
/// 動きは出るときと消えるときだけ（短いフェードと、上から少し下りて大きくなる動き。視差効果を減らす設定ではフェードだけ）。
/// 文が変わるときはクロスフェードし、秒読みは数字だけを変える
@MainActor
final class ActivityPillController {
    private let model = ActivityPillModel()
    private var panel: OverlayPanel?
    /// 出したい状態か（消えるアニメーションの途中に、また出すことがある）
    private var wanted = false
    /// 消えたあとに窓を隠す処理の番号。途中で出し直したら古いものは何もしない
    private var generation = 0
    private var screenObserver: NSObjectProtocol?

    /// 出るときの動き
    private static let appear = Animation.easeOut(duration: 0.22)
    /// 消えるときの動き
    private static let disappear = Animation.easeIn(duration: 0.18)
    /// 文を変えるときのクロスフェード
    private static let crossfade = Animation.easeInOut(duration: 0.2)

    func show(_ display: ActivityDisplay?) {
        if let display {
            present(display)
        } else {
            dismiss()
        }
    }

    // MARK: - 出す・消す

    private func present(_ display: ActivityDisplay) {
        if wanted, let panel, panel.isVisible {
            guard model.display != display else { return }
            withAnimation(Self.crossfade) {
                model.display = display
            }
            return
        }
        wanted = true
        generation += 1
        guard let screen = Self.targetScreen() else { return }
        let layout = Self.layout(for: screen)
        let panel = self.panel ?? makePanel()
        model.layout = layout
        model.display = display
        model.reduceMotion = NSWorkspace.shared.accessibilityDisplayShouldReduceMotion
        model.visible = false
        panel.setFrame(layout.windowFrame, display: false)
        panel.orderFrontRegardless()
        // 消えた形を1回描いてから出す
        let token = generation
        DispatchQueue.main.async { [weak self] in
            MainActor.assumeIsolated {
                guard let self, self.wanted, self.generation == token else { return }
                withAnimation(Self.appear) {
                    self.model.visible = true
                }
            }
        }
    }

    private func dismiss() {
        guard wanted else { return }
        wanted = false
        generation += 1
        let token = generation
        model.reduceMotion = NSWorkspace.shared.accessibilityDisplayShouldReduceMotion
        withAnimation(Self.disappear) {
            model.visible = false
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.3) { [weak self] in
            MainActor.assumeIsolated {
                guard let self, !self.wanted, self.generation == token else { return }
                self.panel?.orderOut(nil)
                self.model.display = nil
            }
        }
    }

    // MARK: - 窓

    private func makePanel() -> OverlayPanel {
        let panel = OverlayPanel.make(size: model.layout.windowFrame.size, level: .statusBar)
        let hosting = NSHostingView(rootView: ActivityPillView(model: model))
        hosting.sizingOptions = []
        panel.contentView = hosting
        self.panel = panel
        // 画面の構成が変わったら、出している間は置き直す
        screenObserver = NotificationCenter.default.addObserver(
            forName: NSApplication.didChangeScreenParametersNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated {
                self?.relayout()
            }
        }
        return panel
    }

    private func relayout() {
        guard wanted, let panel, panel.isVisible, let screen = Self.targetScreen() else { return }
        let layout = Self.layout(for: screen)
        model.layout = layout
        panel.setFrame(layout.windowFrame, display: true)
    }

    /// エージェントが操作する画面。エージェントはポインタのある画面を取得して動かすので、ポインタのある画面にする
    private static func targetScreen() -> NSScreen? {
        let screens = NSScreen.screens
        let index = OverlayGeometry.screenIndex(containing: NSEvent.mouseLocation, in: screens.map { $0.frame })
        return index.map { screens[$0] } ?? NSScreen.main ?? screens.first
    }

    /// 画面ごとの置き場所。メニューバーの高さは、その画面の枠と見える範囲の上端の差と、上の安全領域（カメラの部分）から決める
    private static func layout(for screen: NSScreen) -> OverlayGeometry.PillLayout {
        let inset = OverlayGeometry.topInset(
            screen: screen.frame,
            visible: screen.visibleFrame,
            safeAreaTop: screen.safeAreaInsets.top
        )
        return OverlayGeometry.pillLayout(screen: screen.frame, topInset: inset)
    }
}

/// ピルの寸法と色
enum PillMetrics {
    static let horizontalPadding: CGFloat = 14
    static let indicatorSize: CGFloat = 14
    /// 印と主な文のすき間
    static let indicatorGap: CGFloat = 9
    static let textSize: CGFloat = 13
    static let detailSize: CGFloat = 11
    static let fillOpacity: Double = 0.86
    static let hairlineOpacity: Double = 0.12
    static let shadowOpacity: Double = 0.22
    static let shadowRadius: CGFloat = 14
    static let shadowY: CGFloat = 4
    /// 出るときに上から下りてくる長さと、小さくしておく割合
    static let appearOffset: CGFloat = -6
    static let appearScale: CGFloat = 0.96
}

/// ピルの表示の中身
@MainActor
final class ActivityPillModel: ObservableObject {
    @Published var display: ActivityDisplay?
    @Published var visible = false
    /// 視差効果を減らす設定。オンなら、出るときと消えるときはフェードだけにする
    @Published var reduceMotion = false
    @Published var layout = OverlayGeometry.pillLayout(screen: CGRect(x: 0, y: 0, width: 1440, height: 900), topInset: 24)
}

struct ActivityPillView: View {
    @ObservedObject var model: ActivityPillModel

    var body: some View {
        let layout = model.layout
        let moving = !model.visible && !model.reduceMotion
        ZStack(alignment: .topLeading) {
            Color.clear
            if let display = model.display {
                ActivityCapsule(display: display)
                    .frame(width: layout.pill.width, height: layout.pill.height)
                    .scaleEffect(moving ? PillMetrics.appearScale : 1)
                    .offset(x: layout.pill.minX, y: layout.pill.minY + (moving ? PillMetrics.appearOffset : 0))
                    .opacity(model.visible ? 1 : 0)
            }
        }
        .frame(width: layout.windowFrame.width, height: layout.windowFrame.height, alignment: .topLeading)
        .environment(\.colorScheme, .dark)
        .accessibilityHidden(true)
    }
}

/// カプセルの形と中身。1行で、左から印、主な文、（あれば）添える文。残りの幅はあけておく。
/// 文は Core で表示の桁数に収めてある（主な文が先に幅を取り、添える文は残りに入れる）
struct ActivityCapsule: View {
    let display: ActivityDisplay

    private var phraseID: String {
        if display.kind == .countdown {
            return "countdown|\(display.detail)"
        }
        return "\(display.kind.rawValue)|\(display.text)|\(display.detail)"
    }

    var body: some View {
        HStack(spacing: PillMetrics.indicatorGap) {
            ActivityIndicator(kind: display.kind)
                .frame(width: PillMetrics.indicatorSize, height: PillMetrics.indicatorSize)
            ZStack(alignment: .leading) {
                HStack(spacing: ActivityPhrase.pillSecondaryGap) {
                    Text(display.text)
                        .font(.system(size: PillMetrics.textSize, weight: .semibold))
                        .monospacedDigit()
                        .foregroundStyle(Color.white)
                        .lineLimit(1)
                        .truncationMode(.tail)
                        .layoutPriority(1)
                        .contentTransition(.numericText(countsDown: true))
                    if !display.detail.isEmpty {
                        Text(display.detail)
                            .font(.system(size: PillMetrics.detailSize))
                            .foregroundStyle(Color.white.opacity(0.6))
                            .lineLimit(1)
                            .truncationMode(.tail)
                    }
                }
                .id(phraseID)
                .transition(.opacity)
            }
            Spacer(minLength: 0)
        }
        .padding(.horizontal, PillMetrics.horizontalPadding)
        .background(Capsule(style: .continuous).fill(Color.black.opacity(PillMetrics.fillOpacity)))
        .overlay(
            Capsule(style: .continuous)
                .strokeBorder(Color.white.opacity(PillMetrics.hairlineOpacity), lineWidth: 0.5)
        )
        .shadow(color: Color.black.opacity(PillMetrics.shadowOpacity), radius: PillMetrics.shadowRadius / 2,
                x: 0, y: PillMetrics.shadowY)
    }
}

/// ピルの左の小さな印。動いている間は回る印、待つ間は砂時計、結果は色の付いた記号
struct ActivityIndicator: View {
    let kind: ActivityKind
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        switch kind {
        case .working:
            if reduceMotion {
                Circle()
                    .fill(ActivityPalette.tint(.working))
                    .frame(width: 7, height: 7)
            } else {
                ProgressView()
                    .progressViewStyle(.circular)
                    .controlSize(.small)
                    .scaleEffect(0.7)
            }
        case .waiting:
            symbol("hourglass")
        case .countdown:
            symbol("exclamationmark.triangle.fill")
        case .done:
            symbol("checkmark.circle.fill")
        case .unverified:
            symbol("checkmark.circle")
        case .asked:
            symbol("questionmark.circle.fill")
        case .stopped:
            symbol("stop.circle.fill")
        case .failed:
            symbol("exclamationmark.circle.fill")
        }
    }

    private func symbol(_ name: String) -> some View {
        Image(systemName: name)
            .font(.system(size: 13, weight: .semibold))
            .foregroundStyle(ActivityPalette.tint(kind))
            .transition(.scale(scale: 0.6).combined(with: .opacity))
    }
}
