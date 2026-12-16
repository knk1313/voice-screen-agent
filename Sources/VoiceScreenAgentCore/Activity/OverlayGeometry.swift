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

    private static func clamp(_ value: CGFloat, low: CGFloat, high: CGFloat) -> CGFloat {
        // 収める範囲がない（ものが画面より大きい）ときは、下の端に合わせる
        guard high >= low else { return low }
        return min(max(value, low), high)
    }
}
