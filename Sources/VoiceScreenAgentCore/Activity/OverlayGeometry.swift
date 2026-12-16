import CoreGraphics
import Foundation

/// 「作業中」の表示の位置と大きさ。座標は AppKit のグローバルな座標（左下が原点、上が y の正）。
/// UIに依存しない計算にして、テストで確かめる
public enum OverlayGeometry {
    // MARK: - ポインタの横のラベル

    /// ポインタの右にあけるすき間（矢印の幅のぶん）
    public static let labelGapRight: CGFloat = 16
    /// 左に返したときのすき間
    public static let labelGapLeft: CGFloat = 10
    /// ポインタの下にあけるすき間（矢印の高さのぶん）
    public static let labelGapBelow: CGFloat = 22
    /// 上に返したときのすき間
    public static let labelGapAbove: CGFloat = 10
    /// 画面の端に残す余白
    public static let edgeMargin: CGFloat = 8

    /// ラベルの枠。ふだんはポインタの右下に置き、右の端に入りきらなければ左へ、下の端に入りきらなければ上へ返す。
    /// 最後に画面の中に収める
    public static func labelFrame(pointer: CGPoint, size: CGSize, screen: CGRect) -> CGRect {
        let margin = edgeMargin
        var x = pointer.x + labelGapRight
        if x + size.width > screen.maxX - margin {
            x = pointer.x - labelGapLeft - size.width
        }
        var y = pointer.y - labelGapBelow - size.height
        if y < screen.minY + margin {
            y = pointer.y + labelGapAbove
        }
        x = clamp(x, low: screen.minX + margin, high: screen.maxX - margin - size.width)
        y = clamp(y, low: screen.minY + margin, high: screen.maxY - margin - size.height)
        return CGRect(x: x, y: y, width: size.width, height: size.height)
    }

    /// ポインタを中心にした、決まった大きさの窓の原点。窓は動かすだけで大きさを変えない
    public static func cursorWindowOrigin(pointer: CGPoint, windowSize: CGSize) -> CGPoint {
        CGPoint(x: (pointer.x - windowSize.width / 2).rounded(), y: (pointer.y - windowSize.height / 2).rounded())
    }

    /// 窓の中でのラベルの位置（左上が原点、下が y の正。SwiftUI の座標）。窓からはみ出さないように収める
    public static func labelOffsetInWindow(label: CGRect, windowOrigin: CGPoint, windowSize: CGSize) -> CGPoint {
        let x = label.minX - windowOrigin.x
        let yFromBottom = label.minY - windowOrigin.y
        let top = windowSize.height - (yFromBottom + label.height)
        return CGPoint(
            x: clamp(x, low: 0, high: windowSize.width - label.width).rounded(),
            y: clamp(top, low: 0, high: windowSize.height - label.height).rounded()
        )
    }

    // MARK: - 画面上部のピル

    /// ピルの大きさ。文によらず決まっている（幅も高さも変わらない）。角の丸みは高さの半分（カプセル）
    public static let pillSize = CGSize(width: 400, height: 30)
    /// メニューバーの下端（メニューバーが隠れているときは画面の上端）からピルの上端までのすき間
    public static let pillGap: CGFloat = 8
    /// 窓の左右と下に残す、影のための余白
    public static let pillShadowMargin: CGFloat = 24

    /// ピルを描く透明な窓と、その中のピルの枠（窓の中の座標。左上が原点、SwiftUI の座標）
    public struct PillLayout: Equatable {
        /// 窓の枠（グローバルな座標）。上端はメニューバーの下端（またはカメラの部分の下端）にそろえ、そこより上に出ない
        public var windowFrame: CGRect
        /// ピルの枠（窓の中の座標）
        public var pill: CGRect

        public init(windowFrame: CGRect, pill: CGRect) {
            self.windowFrame = windowFrame
            self.pill = pill
        }
    }

    /// 画面の上端から、ピルを置いてよい所までの高さ。メニューバーの高さ（画面の枠と見える範囲の上端の差）と、
    /// カメラの部分を避ける上の安全領域（ノッチのない画面では0）の大きいほう。
    /// フルスクリーンのスペースでメニューバーが隠れていると前者は0になるが、ノッチのある画面では後者があるので、
    /// カメラの部分の下に入ることはない
    public static func topInset(screen: CGRect, visible: CGRect, safeAreaTop: CGFloat) -> CGFloat {
        let menuBar = screen.maxY - visible.maxY
        // 見える範囲がおかしい（画面より上にある、極端に低い）ときは、メニューバーはないものとみなす
        let reliable = menuBar.isFinite && menuBar >= 0 && menuBar <= screen.height / 4 ? menuBar : 0
        let safe = safeAreaTop.isFinite ? max(0, safeAreaTop) : 0
        return max(reliable, safe)
    }

    /// ピルの窓とピル。画面の横の中央、`topInset` の下に `pillGap` あけて置く。ノッチの有無で見た目は変えない
    public static func pillLayout(screen: CGRect, topInset: CGFloat) -> PillLayout {
        let pillWidth = min(pillSize.width, screen.width)
        let width = min(pillWidth + pillShadowMargin * 2, screen.width)
        let height = pillGap + pillSize.height + pillShadowMargin
        let x = clamp((screen.midX - width / 2).rounded(), low: screen.minX, high: screen.maxX - width)
        let top = screen.maxY - max(0, topInset)
        let frame = CGRect(x: x, y: top - height, width: width, height: height)
        let pill = CGRect(x: ((width - pillWidth) / 2).rounded(), y: pillGap, width: pillWidth, height: pillSize.height)
        return PillLayout(windowFrame: frame, pill: pill)
    }

    /// ポインタのある画面の番号。どの画面にもなければ nil（呼ぶ側は主画面にする）
    public static func screenIndex(containing point: CGPoint, in screens: [CGRect]) -> Int? {
        // ポインタは画面の上端（maxY）や右端にちょうど乗ることがあるので、内側で見つからなければ端も含めて探す
        screens.firstIndex { point.x >= $0.minX && point.x < $0.maxX && point.y >= $0.minY && point.y < $0.maxY }
            ?? screens.firstIndex { point.x >= $0.minX && point.x <= $0.maxX && point.y >= $0.minY && point.y <= $0.maxY }
    }

    private static func clamp(_ value: CGFloat, low: CGFloat, high: CGFloat) -> CGFloat {
        // 収める範囲がない（ものが画面より大きい）ときは、下の端に合わせる
        guard high >= low else { return low }
        return min(max(value, low), high)
    }
}
