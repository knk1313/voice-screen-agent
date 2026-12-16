import AppKit
import QuartzCore
import SwiftUI
import VoiceScreenAgentCore

/// ポインタに付いて動く「作業中」の印とラベル。ラベルは短い形（入力中…、クリック中…、3秒後に実行…）だけを出し、
/// 幅をほぼ一定にする（文は Core で `ActivityPhrase.labelColumns` 桁に収めてある）。
///
/// ほかのアプリが前面にあるとき、公開されたAPIではポインタの形そのものは変えられない（`NSCursor` は自分の窓の上でしか
/// 効かない）。そのため、ポインタの先端に色の付いた輪を重ね、右下に小さなラベルを出して、ポインタの見た目を変える。
/// 窓はクリックを通し、キーウィンドウにならない。位置は画面の更新ごと（`CADisplayLink`）に `NSEvent.mouseLocation` を
/// 読んで合わせる。エージェントが送る合成の移動にも付いていき、許可もいらない
@MainActor
final class CursorCompanionController: NSObject {
    /// ポインタを中心にした決まった大きさの窓。ラベルを右下・左下・右上・左上のどこに返しても収まる
    static let windowSize = CGSize(
        width: 2 * (CursorMetrics.maxLabelWidth + OverlayGeometry.labelGapRight + 12),
        height: 2 * (CursorMetrics.labelHeight + OverlayGeometry.labelGapBelow + 12)
    )

    private let model = CursorCompanionModel()
    private var panel: OverlayPanel?
    private var link: CADisplayLink?
    private var lastPointer: CGPoint?
    /// 隠す処理の番号。途中で出し直したら古いものは何もしない
    private var generation = 0
    private static let labelFont = NSFont.monospacedDigitSystemFont(ofSize: CursorMetrics.textSize, weight: .medium)

    func show(_ display: ActivityDisplay?) {
        guard let display else {
            hide()
            return
        }
        if model.display != display {
            let size = Self.labelSize(for: display.short)
            withAnimation(.easeInOut(duration: 0.18)) {
                model.display = display
            }
            if size != model.labelSize {
                model.labelSize = size
                // ラベルの大きさが変わったら、次の画面の更新で置き直す
                lastPointer = nil
            }
        }
        if model.visible, panel?.isVisible == true {
            return
        }
        generation += 1
        let panel = self.panel ?? makePanel()
        lastPointer = nil
        follow()
        panel.orderFrontRegardless()
        withAnimation(.easeOut(duration: 0.2)) {
            model.visible = true
        }
        startLink()
    }

    private func hide() {
        guard model.visible else { return }
        withAnimation(.easeIn(duration: 0.2)) {
            model.visible = false
        }
        generation += 1
        let token = generation
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.25) { [weak self] in
            MainActor.assumeIsolated {
                guard let self, self.generation == token, !self.model.visible else { return }
                self.stopLink()
                self.panel?.orderOut(nil)
                self.model.display = nil
            }
        }
    }

    // MARK: - ポインタに付いていく

    private func startLink() {
        guard link == nil, let view = panel?.contentView else { return }
        let newLink = view.displayLink(target: self, selector: #selector(step(_:)))
        newLink.add(to: .main, forMode: .common)
        link = newLink
    }

    private func stopLink() {
        link?.invalidate()
        link = nil
    }

    @objc private func step(_ sender: CADisplayLink) {
        follow()
    }

    /// ポインタが動いたときだけ、窓とラベルを置き直す
    private func follow() {
        guard let panel else { return }
        let pointer = NSEvent.mouseLocation
        if let last = lastPointer, last == pointer { return }
        lastPointer = pointer
        let size = Self.windowSize
        let origin = OverlayGeometry.cursorWindowOrigin(pointer: pointer, windowSize: size)
        panel.setFrame(NSRect(origin: origin, size: size), display: false)
        let screen = NSScreen.screens.first { NSMouseInRect(pointer, $0.frame, false) } ?? NSScreen.main
        guard let frame = screen?.frame else { return }
        let label = OverlayGeometry.labelFrame(pointer: pointer, size: model.labelSize, screen: frame)
        let offset = OverlayGeometry.labelOffsetInWindow(label: label, windowOrigin: origin, windowSize: size)
        if offset != model.labelOffset {
            model.labelOffset = offset
        }
    }

    // MARK: - 窓

    private func makePanel() -> OverlayPanel {
        // メニューより手前に出す（エージェントが開いたメニューの上でもラベルが見えるように）
        let panel = OverlayPanel.make(size: Self.windowSize, level: .popUpMenu)
        let hosting = NSHostingView(rootView: CursorCompanionView(model: model, windowSize: Self.windowSize))
        hosting.sizingOptions = []
        panel.contentView = hosting
        self.panel = panel
        return panel
    }

    /// ラベルの大きさ。文の幅を測って決める（SwiftUI の文と同じ字）
    static func labelSize(for text: String) -> CGSize {
        let textWidth = (text as NSString).size(withAttributes: [.font: labelFont]).width + 4
        let width = CursorMetrics.horizontalPadding * 2 + CursorMetrics.dotSize + CursorMetrics.spacing + textWidth
        let clamped = min(max(width.rounded(.up), 44), CursorMetrics.maxLabelWidth)
        return CGSize(width: clamped, height: CursorMetrics.labelHeight)
    }
}

/// ポインタのラベルと輪の寸法
enum CursorMetrics {
    static let textSize: CGFloat = 12
    /// 18桁（12ポイントの全角9文字）と点と余白が入る幅
    static let maxLabelWidth: CGFloat = 150
    static let labelHeight: CGFloat = 24
    static let horizontalPadding: CGFloat = 10
    static let dotSize: CGFloat = 6
    static let spacing: CGFloat = 6
    /// ポインタの先端に重ねる輪の直径
    static let haloSize: CGFloat = 30
}

@MainActor
final class CursorCompanionModel: ObservableObject {
    @Published var display: ActivityDisplay?
    @Published var visible = false
    @Published var labelSize = CGSize(width: 120, height: CursorMetrics.labelHeight)
    /// 窓の中でのラベルの左上（SwiftUI の座標）
    @Published var labelOffset = CGPoint.zero
}

struct CursorCompanionView: View {
    @ObservedObject var model: CursorCompanionModel
    let windowSize: CGSize
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        ZStack(alignment: .topLeading) {
            Color.clear
            if let display = model.display {
                halo(display.kind)
                    .position(x: windowSize.width / 2, y: windowSize.height / 2)
                label(display)
                    .offset(x: model.labelOffset.x, y: model.labelOffset.y)
            }
        }
        .frame(width: windowSize.width, height: windowSize.height, alignment: .topLeading)
        .opacity(model.visible ? 1 : 0)
        .environment(\.colorScheme, .dark)
        .accessibilityHidden(true)
    }

    /// ポインタの先端に重ねる輪。動いている間はゆっくり脈打つ（視差効果を減らす設定では止める）
    private func halo(_ kind: ActivityKind) -> some View {
        let tint = ActivityPalette.tint(kind)
        let pulsing = model.visible && !reduceMotion && !kind.isResult
        return TimelineView(.animation(minimumInterval: 1.0 / 30.0, paused: !pulsing)) { context in
            let t = context.date.timeIntervalSinceReferenceDate
            let scale = pulsing ? 1 + 0.08 * sin(t * 2 * Double.pi / 1.6) : 1
            ZStack {
                Circle()
                    .fill(tint.opacity(0.16))
                Circle()
                    .strokeBorder(tint.opacity(0.9), lineWidth: 2)
            }
            .frame(width: CursorMetrics.haloSize, height: CursorMetrics.haloSize)
            .scaleEffect(scale)
        }
        .frame(width: CursorMetrics.haloSize * 1.2, height: CursorMetrics.haloSize * 1.2)
    }

    private func label(_ display: ActivityDisplay) -> some View {
        HStack(spacing: CursorMetrics.spacing) {
            Circle()
                .fill(ActivityPalette.tint(display.kind))
                .frame(width: CursorMetrics.dotSize, height: CursorMetrics.dotSize)
            Text(display.short)
                .font(.system(size: CursorMetrics.textSize, weight: .medium))
                .monospacedDigit()
                .foregroundStyle(Color.white)
                .lineLimit(1)
                .truncationMode(.tail)
                .contentTransition(.numericText(countsDown: true))
                .id(display.kind == .countdown ? "countdown" : display.short)
                .transition(.opacity)
        }
        .padding(.horizontal, CursorMetrics.horizontalPadding)
        .frame(width: model.labelSize.width, height: model.labelSize.height, alignment: .leading)
        .background(Capsule(style: .continuous).fill(Color.black.opacity(0.82)))
        .overlay(Capsule(style: .continuous).strokeBorder(Color.white.opacity(0.14), lineWidth: 0.5))
        .shadow(color: .black.opacity(0.25), radius: 4, x: 0, y: 1)
    }
}
