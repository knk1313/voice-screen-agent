import Foundation

/// 「作業中」の表示を、読める速さで出すための順番の決まり。時刻を引数で受ける純粋な状態にして、テストで確かめる。
///
/// - 1つの文は少なくとも `minimumDwell`（0.4秒）出す。その間に届いた文は、最後のものだけを待たせて次に出す
/// - 秒読みはすぐに出す（待たせると、止めるための時間が減るため）
/// - 結果（完了、停止しました など）は種類ごとの時間だけ出してから畳む。結果のあとの「表示なし」では畳まない
/// - 前と同じものを受けても何もしない（状態の読み直しで、見せ終えた結果をもう一度出さないため）
public struct ActivitySchedule: Equatable, Sendable {
    /// 1つの文を出し続ける最短の時間（秒）
    public static let minimumDwell: TimeInterval = 0.4

    /// いま出しているもの。nil なら何も出していない
    public private(set) var current: Activity?
    /// `current` を出し始めた時刻
    public private(set) var currentSince: TimeInterval = 0
    /// 次に出すもの（`hasPending` が true のときだけ意味がある。nil は畳む）
    private var pending: Activity?
    private var hasPending = false
    /// 最後に受けたもの
    private var lastReceived: Activity?
    private var hasReceived = false

    public init() {}

    /// 結果を出し続ける時間（秒）。結果でなければ nil
    public static func holdDuration(_ activity: Activity) -> TimeInterval? {
        switch activity.kind {
        case .working, .waiting, .countdown: return nil
        case .done: return activity.detail == nil ? 1.6 : 2.6
        case .stopped: return 1.6
        case .unverified, .failed: return 4.0
        case .asked: return 6.0
        }
    }

    /// 新しい状態を受ける
    public mutating func receive(_ activity: Activity?, now: TimeInterval) {
        if hasReceived && activity == lastReceived { return }
        hasReceived = true
        lastReceived = activity

        guard let activity else {
            // 結果は見せ終えるまで残す。出していなければ待たせているものも捨てる
            guard let current, !current.kind.isResult else {
                clearPending()
                return
            }
            if now - currentSince >= Self.minimumDwell {
                self.current = nil
                clearPending()
            } else {
                pending = nil
                hasPending = true
            }
            return
        }
        if activity == current {
            clearPending()
            return
        }
        if current == nil || activity.kind == .countdown || now - currentSince >= Self.minimumDwell {
            show(activity, now: now)
        } else {
            pending = activity
            hasPending = true
        }
    }

    /// 時刻を進める。待たせていたものを出し、見せ終えた結果を畳む
    public mutating func advance(now: TimeInterval) {
        if hasPending, now - currentSince >= Self.minimumDwell {
            let next = pending
            clearPending()
            if let next {
                show(next, now: now)
            } else {
                current = nil
            }
        }
        if let shown = current, let hold = Self.holdDuration(shown), now - currentSince >= hold {
            current = nil
        }
    }

    /// 次に `advance(now:)` を呼ぶべき時刻。なければ nil（秒読みの間は、表示の秒が変わる時刻を含む）
    public func nextWake(now: TimeInterval) -> TimeInterval? {
        var times: [TimeInterval] = []
        if hasPending {
            times.append(currentSince + Self.minimumDwell)
        }
        if let shown = current {
            if let hold = Self.holdDuration(shown) {
                times.append(currentSince + hold)
            }
            if shown.kind == .countdown, let total = shown.seconds {
                let elapsed = max(0, now - currentSince)
                if elapsed < total {
                    let nextSecond = currentSince + elapsed.rounded(.down) + 1
                    times.append(min(nextSecond, currentSince + total))
                }
            }
        }
        return times.min().map { max($0, now) }
    }

    /// `now` に画面に出すもの。秒読みは残りの秒を入れる。どの文も表示の桁数に収める
    /// （ピルの主な文 `pillMainColumns`、添える文は残りの桁、ラベル `labelColumns`）
    public func display(now: TimeInterval) -> ActivityDisplay? {
        guard let shown = current else { return nil }
        var text = shown.text
        var short = shown.short
        if shown.kind == .countdown {
            let total = shown.seconds ?? 0
            let left = (total - max(0, now - currentSince)).rounded(.up)
            let remaining = left.isFinite ? Int(max(0, min(left, 600))) : 0
            text = ActivityPhrase.countdown(shown.text, remaining: remaining)
            short = ActivityPhrase.shortCountdown(remaining: remaining)
        }
        // 主な文が先に幅を取り、添える文は残りの桁に収める（残りが少なければ出さない）
        let main = ActivityPhrase.fit(text, columns: ActivityPhrase.pillMainColumns)
        let secondaryBudget = ActivityPhrase.pillSecondaryColumns(afterMain: ActivityPhrase.columns(of: main))
        return ActivityDisplay(
            kind: shown.kind,
            text: main,
            detail: ActivityPhrase.fit(shown.detail ?? "", columns: secondaryBudget),
            short: ActivityPhrase.fit(short, columns: ActivityPhrase.labelColumns)
        )
    }

    private mutating func show(_ activity: Activity, now: TimeInterval) {
        current = activity
        currentSince = now
        clearPending()
    }

    private mutating func clearPending() {
        pending = nil
        hasPending = false
    }
}
