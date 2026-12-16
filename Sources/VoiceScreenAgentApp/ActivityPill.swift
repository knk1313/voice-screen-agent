import AppKit
import SwiftUI
import VoiceScreenAgentCore

/// 画面上部の中央（ノッチの位置）に出す「作業中」のピル。
///
/// 黒い形で、ノッチのある画面ではノッチと同じ幅の「首」がメニューバーの高さまで伸び、その下に決まった大きさの「胴」が
/// 広がる（ノッチがそのまま伸びたように見せる）。メニューバーの高さの中ではノッチより広げないので、左右のメニューと
/// メニューバーの項目を隠さない。文と印は胴に置き、カメラの下には置かない。ノッチのない画面では、胴が上端の中央から伸びる。
///
/// 大きさは出している間ずっと同じ（2行の決まった大きさ）。大きさが動くのは開くときと畳むときだけで、
/// 文が変わるときはクロスフェードだけにする。視差効果を減らす設定では、開閉もフェードにする
@MainActor
final class ActivityPillController {
    private let model = ActivityPillModel()
    private var panel: OverlayPanel?
    /// 出したい状態か（畳むアニメーションの途中に、また出すことがある）
    private var wanted = false
    /// 畳んだあとに窓を隠す処理の番号。途中で出し直したら古いものは何もしない
    private var generation = 0
    private var screenObserver: NSObjectProtocol?

    /// 開くときのばね
    private static let expand = Animation.spring(response: 0.42, dampingFraction: 0.82)
    /// 畳むときのばね
    private static let collapse = Animation.spring(response: 0.32, dampingFraction: 0.92)
    /// 文を変えるときのクロスフェード
    private static let crossfade = Animation.easeInOut(duration: 0.2)

    func show(_ display: ActivityDisplay?) {
        if let display {
            present(display)
        } else {
            dismiss()
        }
    }

    // MARK: - 出す・畳む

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
        panel.setFrame(layout.windowFrame, display: false)
        if NSWorkspace.shared.accessibilityDisplayShouldReduceMotion {
            // 形は開いたまま、窓ごとフェードする
            model.expanded = true
            panel.alphaValue = 0
            panel.orderFrontRegardless()
            NSAnimationContext.runAnimationGroup { context in
                context.duration = 0.2
                panel.animator().alphaValue = 1
            }
            return
        }
        model.expanded = false
        panel.alphaValue = 1
        panel.orderFrontRegardless()
        // 畳んだ形（ノッチと同じ形）を1回描いてから開く
        let token = generation
        DispatchQueue.main.async { [weak self] in
            MainActor.assumeIsolated {
                guard let self, self.wanted, self.generation == token else { return }
                withAnimation(Self.expand) {
                    self.model.expanded = true
                }
            }
        }
    }

    private func dismiss() {
        guard wanted else { return }
        wanted = false
        generation += 1
        let token = generation
        if NSWorkspace.shared.accessibilityDisplayShouldReduceMotion {
            if let panel {
                NSAnimationContext.runAnimationGroup { context in
                    context.duration = 0.2
                    panel.animator().alphaValue = 0
                }
            }
        } else {
            withAnimation(Self.collapse) {
                model.expanded = false
            }
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.45) { [weak self] in
            MainActor.assumeIsolated {
                guard let self, !self.wanted, self.generation == token else { return }
                self.panel?.orderOut(nil)
                self.panel?.alphaValue = 1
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

    /// 画面ごとの形。ノッチの大きさは、その画面が知らせる値（上の安全領域と、ノッチの左右の領域の幅）から決める
    private static func layout(for screen: NSScreen) -> OverlayGeometry.PillLayout {
        let notch = OverlayGeometry.notchFrame(
            screen: screen.frame,
            safeAreaTop: screen.safeAreaInsets.top,
            leftWidth: screen.auxiliaryTopLeftArea?.width,
            rightWidth: screen.auxiliaryTopRightArea?.width
        )
        return OverlayGeometry.pillLayout(screen: screen.frame, notch: notch)
    }
}

/// ピルの寸法
enum PillMetrics {
    static let textSize: CGFloat = 13
    static let detailSize: CGFloat = 11
    static let horizontalPadding: CGFloat = 18
    static let indicatorSize: CGFloat = 16
    static let spacing: CGFloat = 10
    /// 胴の下の角の丸み
    static let bottomRadius: CGFloat = 20
    /// ノッチのある画面で、胴の上の外側の角の丸み（メニューバーのすぐ下）
    static let shoulderRadius: CGFloat = 10
    /// 首（ノッチ）の下の角の丸み。畳んだときにノッチの角からはみ出さないように
    static let neckRadius: CGFloat = 9
    /// 開いたとき、首を胴の中へ伸ばす長さ（首と胴の継ぎ目にすき間を作らない）
    static let neckOverlap: CGFloat = 14
}

/// ピルの表示の中身
@MainActor
final class ActivityPillModel: ObservableObject {
    @Published var display: ActivityDisplay?
    /// 開いているか。false のときは畳んだ形（ノッチと同じ形。ノッチのない画面では高さ0）
    @Published var expanded = false
    @Published var layout = OverlayGeometry.pillLayout(screen: CGRect(x: 0, y: 0, width: 1440, height: 900), notch: nil)
}

struct ActivityPillView: View {
    @ObservedObject var model: ActivityPillModel

    var body: some View {
        let layout = model.layout
        let open = model.expanded && model.display != nil
        let bodyFrame = open ? layout.body : layout.collapsedBody
        let hasNeck = layout.neck != nil
        let bodyShape = UnevenRoundedRectangle(
            topLeadingRadius: hasNeck ? PillMetrics.shoulderRadius : 0,
            bottomLeadingRadius: PillMetrics.bottomRadius,
            bottomTrailingRadius: PillMetrics.bottomRadius,
            topTrailingRadius: hasNeck ? PillMetrics.shoulderRadius : 0,
            style: .continuous
        )
        ZStack(alignment: .topLeading) {
            Color.clear
            bodyShape
                .fill(Color.black)
                .frame(width: bodyFrame.width, height: bodyFrame.height)
                .shadow(color: .black.opacity(open ? 0.28 : 0), radius: 10, x: 0, y: 3)
                .offset(x: bodyFrame.minX, y: bodyFrame.minY)
            if let neck = layout.neck {
                UnevenRoundedRectangle(
                    topLeadingRadius: 0,
                    bottomLeadingRadius: PillMetrics.neckRadius,
                    bottomTrailingRadius: PillMetrics.neckRadius,
                    topTrailingRadius: 0,
                    style: .continuous
                )
                .fill(Color.black)
                .frame(width: neck.width, height: neck.height + min(PillMetrics.neckOverlap, bodyFrame.height))
                .offset(x: neck.minX, y: neck.minY)
            }
            if open, let display = model.display {
                ActivityPillContent(display: display)
                    .frame(width: layout.body.width, height: layout.body.height)
                    .offset(x: layout.body.minX, y: layout.body.minY)
                    .transition(.opacity)
            }
        }
        .frame(width: layout.windowFrame.width, height: layout.windowFrame.height, alignment: .topLeading)
        .environment(\.colorScheme, .dark)
        .accessibilityHidden(true)
    }
}

/// ピルの中身。いつも2行（1行目に動き、2行目に指示・一言・止め方・結末）。文が変わったらクロスフェードし、
/// 秒読みは数字だけを変える。文は Core で表示の桁数に収めてある
struct ActivityPillContent: View {
    let display: ActivityDisplay

    private var phraseID: String {
        if display.kind == .countdown {
            return "countdown|\(display.detail)"
        }
        return "\(display.kind.rawValue)|\(display.text)|\(display.detail)"
    }

    var body: some View {
        HStack(spacing: PillMetrics.spacing) {
            ActivityIndicator(kind: display.kind)
                .frame(width: PillMetrics.indicatorSize, height: PillMetrics.indicatorSize)
            ZStack(alignment: .leading) {
                VStack(alignment: .leading, spacing: 2) {
                    Text(display.text)
                        .font(.system(size: PillMetrics.textSize, weight: .semibold))
                        .monospacedDigit()
                        .foregroundStyle(Color.white)
                        .lineLimit(1)
                        .truncationMode(.tail)
                        .contentTransition(.numericText(countsDown: true))
                    // 2行目はいつも置く（空でも高さを保つ）
                    Text(display.detail.isEmpty ? " " : display.detail)
                        .font(.system(size: PillMetrics.detailSize))
                        .foregroundStyle(Color.white.opacity(0.6))
                        .lineLimit(1)
                        .truncationMode(.tail)
                }
                .id(phraseID)
                .transition(.opacity)
            }
            Spacer(minLength: 0)
        }
        .padding(.horizontal, PillMetrics.horizontalPadding)
    }
}

/// ピルの左の小さな印。動いている間は回る印、待つ間は砂時計、結果は記号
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
                    .scaleEffect(0.75)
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
            .font(.system(size: 14, weight: .semibold))
            .foregroundStyle(ActivityPalette.tint(kind))
            .transition(.scale(scale: 0.6).combined(with: .opacity))
    }
}
