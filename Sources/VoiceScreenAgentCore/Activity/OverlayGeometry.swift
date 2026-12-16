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

    /// ノッチの枠。ノッチのない画面（上の安全領域がない、左右の領域がわからない）は nil。
    /// `leftWidth` と `rightWidth` は `NSScreen.auxiliaryTopLeftArea` と `auxiliaryTopRightArea` の幅
    public static func notchFrame(screen: CGRect, safeAreaTop: CGFloat, leftWidth: CGFloat?, rightWidth: CGFloat?) -> CGRect? {
        guard safeAreaTop > 0, let left = leftWidth, let right = rightWidth else { return nil }
        let width = screen.width - left - right
        guard width > 0, width < screen.width else { return nil }
        return CGRect(x: screen.minX + left, y: screen.maxY - safeAreaTop, width: width, height: safeAreaTop)
    }

    /// ピルを描く、透明で決まった大きさの窓と、その中の形。窓の中の座標は左上が原点（SwiftUI の座標）。
    ///
    /// ノッチのある画面では、形は2つの部分からなる。
    /// - 首：ノッチと同じ位置・同じ幅で、上端からメニューバーの高さ（`safeAreaInsets.top`）まで。カメラの部分に重なり、
    ///   ノッチがそのまま伸びたように見せる。メニューバーの高さの中では、ノッチより広げない（左右のメニューと
    ///   メニューバーの項目を隠さない）
    /// - 胴：メニューバーのすぐ下から始まる、決まった大きさの部分。文と印はすべてここに置く（カメラの下には置かない）
    ///
    /// ノッチのない画面では首がなく、胴が画面の上端から始まる
    public struct PillLayout: Equatable {
        /// 窓の枠（グローバルな座標。画面の上端に付ける）
        public var windowFrame: CGRect
        /// 首の枠（窓の中の座標）。ノッチがなければ nil
        public var neck: CGRect?
        /// 広げたときの胴の枠（窓の中の座標）。大きさは文によらず決まっている
        public var body: CGRect
        /// 畳んだときの胴の枠（首の真下で高さ0。ノッチがなければ上端の細い幅）
        public var collapsedBody: CGRect

        public init(windowFrame: CGRect, neck: CGRect?, body: CGRect, collapsedBody: CGRect) {
            self.windowFrame = windowFrame
            self.neck = neck
            self.body = body
            self.collapsedBody = collapsedBody
        }
    }

    /// 広げたピルの胴の幅（2行の文と印が入る決まった幅）
    public static let pillBodyWidth: CGFloat = 360
    /// 広げたピルの胴の高さ（いつも2行）
    public static let pillBodyHeight: CGFloat = 52
    /// ノッチがピルより広いときに、胴の左右に足す幅
    public static let pillBodyOverhang: CGFloat = 40
    /// 窓の左右と下に残す、影のための余白
    public static let pillShadowMargin: CGFloat = 24
    /// ノッチのない画面で畳んだときの幅
    public static let pillCollapsedWidth: CGFloat = 96

    /// ピルの窓と形。ノッチがあればノッチの中心に合わせ、なければ画面の上端の中央に付ける。
    /// どの値も、その画面が知らせる値（`screen`、`notch`）から決め、ノッチの幅を決め打ちしない
    public static func pillLayout(screen: CGRect, notch: CGRect?) -> PillLayout {
        let neckHeight = notch?.height ?? 0
        let neckWidth = notch?.width ?? 0
        let bodyWidth = min(max(pillBodyWidth, neckWidth + pillBodyOverhang), screen.width)
        let width = min(bodyWidth + pillShadowMargin * 2, screen.width)
        let height = neckHeight + pillBodyHeight + pillShadowMargin
        let centerX = notch?.midX ?? screen.midX
        let x = clamp((centerX - width / 2).rounded(), low: screen.minX, high: screen.maxX - width)
        let frame = CGRect(x: x, y: screen.maxY - height, width: width, height: height)
        // 窓の中での中心。窓を画面の中に寄せたときもノッチ（または画面）の中心に合わせる
        let localCenter = centerX - x
        let body = CGRect(x: localCenter - bodyWidth / 2, y: neckHeight, width: bodyWidth, height: pillBodyHeight)
        guard let notch else {
            let collapsed = CGRect(x: localCenter - pillCollapsedWidth / 2, y: 0, width: pillCollapsedWidth, height: 0)
            return PillLayout(windowFrame: frame, neck: nil, body: body, collapsedBody: collapsed)
        }
        let neck = CGRect(x: notch.minX - x, y: 0, width: notch.width, height: notch.height)
        let collapsed = CGRect(x: neck.minX, y: neckHeight, width: neck.width, height: 0)
        return PillLayout(windowFrame: frame, neck: neck, body: body, collapsedBody: collapsed)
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
