import CoreGraphics
import Foundation
import Testing
@testable import VoiceScreenAgentCore

/// 「作業中」の表示を出す速さ（最短の時間、結果を見せる時間、秒読み）と、位置の計算のテスト
struct ActivityScheduleTests {
    private let thinking = Activity.working("考え中…")
    private let click = Activity.working("クリック中…")
    private let typing = Activity.working("「hello」と入力中…")

    @Test func 最初の文はすぐに出す() {
        var s = ActivitySchedule()
        s.receive(thinking, now: 10)
        #expect(s.current == thinking)
        #expect(s.display(now: 10) == ActivityDisplay(kind: .working, text: "考え中…", detail: "", short: "考え中…"))
        #expect(s.nextWake(now: 10) == nil)
    }

    @Test func 速く変わる文は最短の時間だけ待たせて最後のものを出す() {
        var s = ActivitySchedule()
        s.receive(thinking, now: 0)
        s.receive(click, now: 0.1)
        s.receive(typing, now: 0.2)
        // 0.4秒たつまでは前の文のまま。間の「クリック中…」は飛ばす
        #expect(s.current == thinking)
        #expect(s.nextWake(now: 0.2) == ActivitySchedule.minimumDwell)
        s.advance(now: 0.39)
        #expect(s.current == thinking)
        s.advance(now: 0.4)
        #expect(s.current == typing)
        #expect(s.currentSince == 0.4)
        #expect(s.nextWake(now: 0.4) == nil)
    }

    @Test func 間があいた文はすぐに出す() {
        var s = ActivitySchedule()
        s.receive(thinking, now: 0)
        s.receive(click, now: 1)
        #expect(s.current == click)
    }

    @Test func 待たせている間に元の文に戻ったら待たせたものを捨てる() {
        var s = ActivitySchedule()
        s.receive(thinking, now: 0)
        s.receive(click, now: 0.1)
        s.receive(thinking, now: 0.2)
        s.advance(now: 1)
        #expect(s.current == thinking)
        #expect(s.currentSince == 0)
    }

    @Test func 秒読みは待たせずにすぐ出し秒を数える() {
        var s = ActivitySchedule()
        s.receive(thinking, now: 0)
        let countdown = Activity.countdown("⌘Deleteを入力", seconds: 3)
        s.receive(countdown, now: 0.1)
        #expect(s.current == countdown)
        #expect(s.display(now: 0.1)?.text == "3秒後に⌘Deleteを入力…")
        #expect(s.display(now: 0.1)?.detail == "Escで止められます")
        #expect(s.display(now: 0.1)?.short == "3秒後に実行…")
        #expect(s.display(now: 3.1)?.short == "まもなく実行…")
        #expect(s.display(now: 1.15)?.text == "2秒後に⌘Deleteを入力…")
        #expect(s.display(now: 2.6)?.text == "1秒後に⌘Deleteを入力…")
        #expect(s.display(now: 3.1)?.text == "まもなく⌘Deleteを入力…")
        // 次に起きるのは、表示の秒が変わる時刻
        let wake = s.nextWake(now: 0.1) ?? 0
        #expect(abs(wake - 1.1) < 0.0001)
        let late = s.nextWake(now: 2.5) ?? 0
        #expect(abs(late - 3.1) < 0.0001)
        #expect(s.nextWake(now: 3.2) == nil)
    }

    @Test func 結果は決まった時間だけ出して畳む() {
        var s = ActivitySchedule()
        s.receive(click, now: 0)
        let done = Activity.result(.done, "完了")
        s.receive(done, now: 1)
        #expect(s.current == done)
        #expect(s.nextWake(now: 1) == 2.6)
        s.advance(now: 2.5)
        #expect(s.current == done)
        s.advance(now: 2.6)
        #expect(s.current == nil)
        #expect(s.display(now: 2.6) == nil)
        // 同じ結果を受け直しても、もう一度は出さない（状態の読み直し）
        s.receive(done, now: 3)
        #expect(s.current == nil)
    }

    @Test func 結果のあとの表示なしでは結果を畳まない() {
        var s = ActivitySchedule()
        let stopped = Activity.result(.stopped, "停止しました")
        s.receive(stopped, now: 0)
        s.receive(nil, now: 0.1)
        #expect(s.current == stopped)
        s.advance(now: 1.0)
        #expect(s.current == stopped)
        s.advance(now: 1.6)
        #expect(s.current == nil)
    }

    @Test func 結果を見せている間に次の指示が始まれば入れ替える() {
        var s = ActivitySchedule()
        s.receive(.result(.asked, "質問があります", detail: "どの日ですか？"), now: 0)
        s.receive(.working("指示を送信中…"), now: 2)
        #expect(s.current?.text == "指示を送信中…")
        #expect(s.nextWake(now: 2) == nil)
    }

    @Test func 動いている途中で消えたら最短の時間のあとに畳む() {
        var s = ActivitySchedule()
        s.receive(thinking, now: 0)
        s.receive(nil, now: 0.1)
        #expect(s.current == thinking)
        s.advance(now: 0.4)
        #expect(s.current == nil)
        var t = ActivitySchedule()
        t.receive(thinking, now: 0)
        t.receive(nil, now: 2)
        #expect(t.current == nil)
    }

    @Test func 結果を見せる時間() {
        #expect(ActivitySchedule.holdDuration(.working("x")) == nil)
        #expect(ActivitySchedule.holdDuration(.countdown("x", seconds: 3)) == nil)
        #expect(ActivitySchedule.holdDuration(.result(.done, "完了")) == 1.6)
        #expect(ActivitySchedule.holdDuration(.result(.done, "完了", detail: "要約")) == 2.6)
        #expect(ActivitySchedule.holdDuration(.result(.stopped, "停止しました")) == 1.6)
        #expect(ActivitySchedule.holdDuration(.result(.failed, "うまくいきませんでした")) == 4.0)
        #expect(ActivitySchedule.holdDuration(.result(.asked, "質問があります")) == 6.0)
    }

    // MARK: - 位置

    private let screen = CGRect(x: 0, y: 0, width: 1440, height: 900)
    private let size = CGSize(width: 120, height: 24)

    @Test func ラベルはふだんポインタの右下に置く() {
        let f = OverlayGeometry.labelFrame(pointer: CGPoint(x: 500, y: 500), size: size, screen: screen)
        #expect(f.minX == 516)
        #expect(f.maxY == 478)
        #expect(f.size == size)
    }

    @Test func 右の端では左に返す() {
        let f = OverlayGeometry.labelFrame(pointer: CGPoint(x: 1400, y: 500), size: size, screen: screen)
        #expect(f.maxX == 1390)
        #expect(f.maxY == 478)
    }

    @Test func 下の端では上に返す() {
        let f = OverlayGeometry.labelFrame(pointer: CGPoint(x: 500, y: 20), size: size, screen: screen)
        #expect(f.minY == 30)
        #expect(f.minX == 516)
    }

    @Test func 右下の角では左上に返す() {
        let f = OverlayGeometry.labelFrame(pointer: CGPoint(x: 1435, y: 5), size: size, screen: screen)
        #expect(f.maxX == 1425)
        #expect(f.minY == 15)
    }

    @Test func 上の端と左の端では画面の中に収める() {
        let top = OverlayGeometry.labelFrame(pointer: CGPoint(x: 2, y: 899), size: size, screen: screen)
        #expect(top.minX == 18)
        #expect(top.maxY <= screen.maxY - OverlayGeometry.edgeMargin)
        let wide = OverlayGeometry.labelFrame(pointer: CGPoint(x: 100, y: 500), size: CGSize(width: 2000, height: 24), screen: screen)
        #expect(wide.minX == OverlayGeometry.edgeMargin)
    }

    @Test func 二つ目の画面の座標でも同じに置く() {
        let second = CGRect(x: 1440, y: -200, width: 1920, height: 1080)
        let f = OverlayGeometry.labelFrame(pointer: CGPoint(x: 3350, y: -190), size: size, screen: second)
        #expect(f.maxX == 3340)
        #expect(f.minY == -180)
    }

    @Test func 窓の中のラベルの位置() {
        let windowSize = CGSize(width: 600, height: 120)
        let pointer = CGPoint(x: 500.4, y: 500.6)
        let origin = OverlayGeometry.cursorWindowOrigin(pointer: pointer, windowSize: windowSize)
        #expect(origin == CGPoint(x: 200, y: 441))
        let label = CGRect(x: 516, y: 454, width: 120, height: 24)
        let offset = OverlayGeometry.labelOffsetInWindow(label: label, windowOrigin: CGPoint(x: 200, y: 440), windowSize: windowSize)
        // 窓の左から316、上から120-(14+24)=82
        #expect(offset == CGPoint(x: 316, y: 82))
        // はみ出す位置は窓の中に収める
        let outside = OverlayGeometry.labelOffsetInWindow(label: CGRect(x: 1000, y: 0, width: 120, height: 24),
                                                          windowOrigin: CGPoint(x: 200, y: 440), windowSize: windowSize)
        #expect(outside == CGPoint(x: 480, y: 96))
    }

    @Test func 表示は桁数に収め2行目はいつもある() {
        var s = ActivitySchedule()
        let long = String(repeating: "あ", count: 60)
        s.receive(.working(long, detail: long), now: 0)
        let d = s.display(now: 0)
        #expect(ActivityPhrase.columns(of: d?.text ?? "") <= ActivityPhrase.pillPrimaryColumns)
        #expect(ActivityPhrase.columns(of: d?.detail ?? "") <= ActivityPhrase.pillSecondaryColumns)
        #expect(ActivityPhrase.columns(of: d?.short ?? "") <= ActivityPhrase.labelColumns)
        var t = ActivitySchedule()
        t.receive(.working("考え中…"), now: 0)
        #expect(t.display(now: 0)?.detail == "")
    }

    // 代表的な値。実行時は画面が知らせる値を使う（ノッチの幅は決め打ちしない）
    private let mbp14 = CGRect(x: 0, y: 0, width: 1512, height: 982)
    private let mbp16 = CGRect(x: 0, y: 0, width: 1728, height: 1117)

    @Test func ノッチの枠() {
        let notch = OverlayGeometry.notchFrame(screen: mbp14, safeAreaTop: 38, leftWidth: 662, rightWidth: 662)
        #expect(notch == CGRect(x: 662, y: 944, width: 188, height: 38))
        let notch16 = OverlayGeometry.notchFrame(screen: mbp16, safeAreaTop: 38, leftWidth: 768, rightWidth: 766)
        #expect(notch16 == CGRect(x: 768, y: 1079, width: 194, height: 38))
        #expect(OverlayGeometry.notchFrame(screen: mbp14, safeAreaTop: 0, leftWidth: 662, rightWidth: 662) == nil)
        #expect(OverlayGeometry.notchFrame(screen: mbp14, safeAreaTop: 38, leftWidth: nil, rightWidth: 662) == nil)
        #expect(OverlayGeometry.notchFrame(screen: mbp14, safeAreaTop: 38, leftWidth: 800, rightWidth: 800) == nil)
    }

    /// ノッチのある画面での形の決まり（14インチと16インチの代表的な値で確かめる）
    private func checkNotched(screen: CGRect, notch: CGRect) {
        let layout = OverlayGeometry.pillLayout(screen: screen, notch: notch)
        let w = layout.windowFrame
        #expect(w.maxY == screen.maxY)
        guard let neck = layout.neck else {
            Issue.record("ノッチがあるのに首がない")
            return
        }
        // 首はノッチとちょうど同じ位置・幅・高さ（窓の中の座標を画面の座標に戻して比べる）
        #expect(w.minX + neck.minX == notch.minX)
        #expect(neck.width == notch.width)
        #expect(neck.minY == 0)
        #expect(neck.height == notch.height)
        // 胴はメニューバー（ノッチの高さ）のすぐ下から始まり、メニューバーの高さの中には広がらない
        #expect(layout.body.minY == notch.height)
        #expect(layout.body.width == OverlayGeometry.pillBodyWidth)
        #expect(layout.body.height == OverlayGeometry.pillBodyHeight)
        #expect(w.minX + layout.body.midX == notch.midX)
        // 胴は窓の中に収まり、影の余白も残る
        #expect(layout.body.minX >= 0)
        #expect(layout.body.maxX <= w.width)
        #expect(layout.body.maxY + OverlayGeometry.pillShadowMargin == w.height)
        // 畳んだ形はノッチと同じ（胴は首の真下で高さ0、幅はノッチと同じ）
        #expect(layout.collapsedBody.minX == neck.minX)
        #expect(layout.collapsedBody.width == neck.width)
        #expect(layout.collapsedBody.minY == notch.height)
        #expect(layout.collapsedBody.height == 0)
    }

    @Test func ノッチのある画面では首がノッチと重なり文はその下に出す() {
        checkNotched(screen: mbp14, notch: CGRect(x: 662, y: 944, width: 188, height: 38))
        checkNotched(screen: mbp16, notch: CGRect(x: 768, y: 1079, width: 194, height: 38))
        // ピルより広いノッチ（仮の値）でも、胴はノッチより広くする
        let wide = OverlayGeometry.pillLayout(screen: mbp16, notch: CGRect(x: 664, y: 1079, width: 400, height: 38))
        #expect(wide.body.width == 400 + OverlayGeometry.pillBodyOverhang)
    }

    @Test func ノッチのない画面では上端の中央から伸ばす() {
        let external = CGRect(x: -1920, y: 100, width: 1920, height: 1080)
        let layout = OverlayGeometry.pillLayout(screen: external, notch: nil)
        #expect(layout.neck == nil)
        #expect(layout.body.minY == 0)
        #expect(layout.body.size == CGSize(width: OverlayGeometry.pillBodyWidth, height: OverlayGeometry.pillBodyHeight))
        #expect(layout.collapsedBody.height == 0)
        #expect(layout.windowFrame.maxY == external.maxY)
        #expect(layout.windowFrame.minX + layout.body.midX == external.midX)
        // 狭い画面では画面の幅に収める
        let narrow = OverlayGeometry.pillLayout(screen: CGRect(x: 0, y: 0, width: 300, height: 300), notch: nil)
        #expect(narrow.windowFrame.width == 300)
        #expect(narrow.windowFrame.minX == 0)
        #expect(narrow.body.minX >= 0)
    }

    @Test func ピルはポインタのある画面に出しそれぞれの画面の形を使う() {
        // 内蔵の画面（ノッチあり）と、右に置いた外部の画面（ノッチなし）
        let builtIn = mbp14
        let external = CGRect(x: 1512, y: -200, width: 2560, height: 1440)
        let screens = [builtIn, external]
        #expect(OverlayGeometry.screenIndex(containing: CGPoint(x: 700, y: 500), in: screens) == 0)
        #expect(OverlayGeometry.screenIndex(containing: CGPoint(x: 2000, y: 1000), in: screens) == 1)
        // 上端と右端にちょうど乗ったポインタ
        #expect(OverlayGeometry.screenIndex(containing: CGPoint(x: 700, y: 982), in: screens) == 0)
        #expect(OverlayGeometry.screenIndex(containing: CGPoint(x: 4072, y: 0), in: screens) == 1)
        #expect(OverlayGeometry.screenIndex(containing: CGPoint(x: -50, y: 0), in: screens) == nil)
        let onBuiltIn = OverlayGeometry.pillLayout(screen: builtIn, notch: CGRect(x: 662, y: 944, width: 188, height: 38))
        let onExternal = OverlayGeometry.pillLayout(screen: external, notch: nil)
        #expect(onBuiltIn.neck != nil)
        #expect(onExternal.neck == nil)
        #expect(onExternal.windowFrame.maxY == external.maxY)
        #expect(onExternal.windowFrame.minX >= external.minX)
        #expect(onBuiltIn.windowFrame.maxX <= builtIn.maxX)
    }
}
