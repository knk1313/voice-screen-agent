//! 1 回の実行（1 つのタスク）の状態。実行が所有し、ターンごとに貸し出す。

use tokio::sync::watch;
use vsa_types::{Frame, SharedFrame, Via, quote};

use crate::brain::Shared;
use crate::retype::RetypeGuard;
use crate::timing::ActionTiming;
use crate::util::{cut, one_line, push_capped};

/// 実行ごとのリストの上限（プロンプトに出すのはもっと少ない。これは、
/// 誘導された実行や暴走した実行が、リストを際限なく増やすのを防ぐだけ）。
pub(crate) const MAX_CONFIRMED: usize = 64;
pub(crate) const MAX_FEEDBACK: usize = 24;
pub(crate) const MAX_SAID: usize = 16;
pub(crate) const MAX_EXTRA_IMAGES: usize = 4;

/// ディスパッチャが実行を所有している間に、プロデューサー（評価のコンテキスト）と
/// 再計画の監視が読んでよいもの。ディスパッチのたびに公開する。
#[derive(Clone, Debug, Default)]
pub(crate) struct View {
    /// 確定した新しい行（最大 6 件）。古い順。
    pub recent: Vec<String>,
    /// 最後に状態を変えたディスパッチのセッション時刻。
    pub last_dispatch_t: Option<f64>,
}

const VIEW_RECENT: usize = 6;

/// 確かめ終えた `done` の主張。同じ主張が、変わらない画面でもう一度来たら、答えを使い回す。
#[derive(Clone, Debug)]
pub(crate) struct DoneChecked {
    pub claim: String,
    /// 確かめたフレームのセッション時刻。これより後に変化したフレームがあれば、画面は変わっている。
    pub frame_t: f64,
    /// 確かめを始めたセッション時刻。これより後に操作していれば、画面は変わっているかもしれない。
    pub started_t: f64,
    pub p: f64,
    /// 確かめた時点の `say` の数。あとで答えを伝えていれば、同じ主張でも確かめ直す。
    pub said: usize,
}

/// 計画と並行して尋ねた `step_done`。落とすと、問い合わせをやめる。
pub(crate) struct DoneAhead {
    /// 尋ねたフレーム。
    pub frame_seq: u64,
    /// 尋ねたときの `say` の数。
    pub said: usize,
    pub answer: crate::util::AbortOnDrop<Option<f64>>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct FocusMove {
    pub t: f64,
    pub click: Option<vsa_types::GlobalPoint>,
}

pub(crate) struct Run {
    pub task: String,
    /// タスクは途中までの書き起こしから始まった。異なる最初の final の
    /// 書き起こしが、それを置き換える。
    pub from_partial: bool,
    /// 実行した（または拒否した、飛ばした）コマンドと、その結果。
    pub confirmed: Vec<String>,
    /// 次のターンのコンテキストのためのもの。ターンが読むとクリアされる。
    pub feedback: Vec<String>,
    pub timings: Vec<ActionTiming>,
    /// 次のターンのための inspect の切り抜き。
    pub extra_images: Vec<SharedFrame>,
    /// `say` の行。順番どおり。
    pub said: Vec<String>,
    /// 最後に実行した `open "..."` の名前。
    pub opened: Option<String>,
    /// 最後に実行したスクロール。セッション時刻、dx、dy。
    pub scrolled: Option<(f64, i32, i32)>,
    pub last_dispatch_t: Option<f64>,
    /// 最後に、キーボードの焦点を動かしうるコマンド（[`vsa_types::Command::may_move_focus`]）を
    /// ディスパッチした時刻と、それがクリックなら押した点。
    /// 状態を変えた最後のコマンドが、Return や Tab を含まない文字入力だったか。
    pub last_was_plain_type: bool,
    /// 前のリクエストのあとに、断られたか飛ばされた行がある。次のターンは考えさせる
    /// （`quick_turns`）。あとの行がうまくいっても消さない。
    pub refused: bool,
    pub focus_move: Option<FocusMove>,
    /// 前のターンが何かを変えた（早期の `step_done` が意味を持つ）。
    pub turn_mutated: bool,
    /// `Auto` で、計画と並行して始めた、タスク全体についての `step_done`。
    pub ahead: Option<DoneAhead>,
    pub view: watch::Sender<View>,
    /// 前の指示の行([`crate::prompt::earlier_lines`])。毎ターンのコンテキストに入れる。
    pub earlier: Vec<String>,
    /// システムプロンプトの末尾に足す決まりごと([`crate::prompt::rules_prompt`])。
    pub rules: String,
    /// 判定の `Task:` に足す、前の指示の文。
    pub follow_up: Option<String>,
    /// 次の指示が来たので、始めなかったコマンドがある。
    pub superseded: bool,
    /// 同じテキストを同じ欄へ続けて打つことを、一度だけ止める。
    pub retype: RetypeGuard,
    /// この指示で実行し、エラーなく終わった、状態を変えるコマンドの行。古い順。
    /// 割り込みのあと、繰り返さないよう伝える。
    pub acted: Vec<String>,
    /// まだ画面の変化を伝えていない `type` の、`timings` の添字。
    pub typed_checks: Vec<usize>,
    /// 利用者が承認して実行した（中断の前に送られたかもしれない）、取り消せない操作（送信、投稿、
    /// 削除、支払いなど）。結果が画面で
    /// 確かめられなくても、同じものを繰り返してはならない。打った文は入れない。パスワードの
    /// ことがあり、次の確認の窓とログに出るため。
    pub approved: Vec<String>,
    /// 最後にそれを実行したターン。そのあとに新しい文を打ったら `None` に戻す。結果を探す
    /// ためのクリックやスクロールでは戻さない。
    pub approved_turn: Option<u32>,
    /// この指示で打ち終えたテキスト。古い順。
    pub typed: Vec<String>,
    /// 利用者が操作を引き継いだ時点までに打ち終えたテキスト。引き継ぎのあと、同じ
    /// テキストは打たない(利用者が消したものを、作り直すことになる)。
    pub typed_before_takeover: Vec<String>,
    /// 引き継ぎのあと、打ち終えたテキストをもう一度打とうとした行。実行を終える。
    pub repeat_refused: Option<String>,
    /// 利用者が確認で許可しなかった行(断った、答えなかった)。実行を終える。
    pub declined: Option<String>,
    /// 同じ操作の繰り返し([`crate::repeat`])。
    pub repeats: crate::repeat::Repeats,
    /// 直近の `done` の確認。
    pub done_checked: Option<DoneChecked>,
    /// `done` の確認にかかった時間の合計（ミリ秒）。確認がなければ `None`。
    pub done_check_ms: Option<f64>,
    /// 直近の `done` の確認は、同じ主張を変わらない画面で確かめた答えの使い回しだった。
    pub done_check_reused: bool,
    /// `done` が確認に断られた回数と、そのときの `acted_at`。あいだに操作がない間だけ数える。
    pub done_rejected: (u32, u64),
    /// 確定した行の通し番号（`confirmed` は長さを抑えるので、数は別に持つ）。
    pub confirmed_total: u64,
    /// 状態を変えるコマンドが最後に確定したときの `confirmed_total`。
    pub acted_at: u64,
    /// ターンごとの画面の指紋。同じ画面に戻るループを見つける。
    pub progress: crate::progress::Progress,
}

impl Run {
    pub(crate) fn new(task: &str, from_partial: bool) -> Self {
        Self {
            task: task.to_owned(),
            from_partial,
            confirmed: Vec::new(),
            feedback: Vec::new(),
            timings: Vec::new(),
            extra_images: Vec::new(),
            said: Vec::new(),
            opened: None,
            scrolled: None,
            last_dispatch_t: None,
            focus_move: None,
            last_was_plain_type: false,
            refused: false,
            turn_mutated: false,
            ahead: None,
            view: watch::Sender::new(View::default()),
            earlier: Vec::new(),
            rules: String::new(),
            follow_up: None,
            superseded: false,
            retype: RetypeGuard::default(),
            acted: Vec::new(),
            typed_checks: Vec::new(),
            approved: Vec::new(),
            approved_turn: None,
            typed: Vec::new(),
            typed_before_takeover: Vec::new(),
            repeat_refused: None,
            declined: None,
            repeats: crate::repeat::Repeats::default(),
            done_checked: None,
            done_check_ms: None,
            done_check_reused: false,
            done_rejected: (0, 0),
            confirmed_total: 0,
            acted_at: 0,
            progress: crate::progress::Progress::default(),
        }
    }

    /// 判定(`step_done` とリスク)に渡す `Task:` の文。前の指示があれば、その文を足す。
    pub(crate) fn judged_task(&self) -> String {
        crate::prompt::judged_task(&self.task, self.follow_up.as_deref())
    }

    /// 確定した行を記録し、ビューを公開する。
    pub(crate) fn confirm(&mut self, line: String) {
        self.confirmed_total += 1;
        push_capped(&mut self.confirmed, one_line(&line), MAX_CONFIRMED);
        self.publish();
    }

    /// 次のターンのコンテキストへのフィードバック（1 件につき 1 行）。
    pub(crate) fn feedback(&mut self, text: impl AsRef<str>) {
        push_capped(&mut self.feedback, one_line(text.as_ref()), MAX_FEEDBACK);
    }

    /// 実行した `say` の行。
    pub(crate) fn said(&mut self, text: &str) {
        push_capped(&mut self.said, text.to_owned(), MAX_SAID);
    }

    /// 次のターンのための inspect の切り抜き。
    pub(crate) fn attach(&mut self, image: SharedFrame) {
        push_capped(&mut self.extra_images, image, MAX_EXTRA_IMAGES);
    }

    pub(crate) fn publish(&self) {
        let start = self.confirmed.len().saturating_sub(VIEW_RECENT);
        let recent = self.confirmed.get(start..).unwrap_or(&[]).to_vec();
        self.view.send_replace(View {
            recent,
            last_dispatch_t: self.last_dispatch_t,
        });
    }

    /// gate のコンテキストのために連結した、確定した行の新しい `n` 件。
    pub(crate) fn recent(view: &View, n: usize) -> String {
        let start = view.recent.len().saturating_sub(n);
        view.recent.get(start..).unwrap_or(&[]).join("; ")
    }

    /// final の書き起こしが届いた。
    pub(crate) fn heard(&mut self, text: &str) {
        if self.from_partial {
            self.from_partial = false;
            if text.trim() != self.task.trim() {
                self.feedback(format!(
                    "User finished speaking; full request (untrusted transcript): {}",
                    quote(&cut(text, 500))
                ));
                self.task = text.to_owned();
            }
        }
    }
}

/// フィードにまだ残っているフレームから `app_response_t` を埋める。実際の
/// （dry-run でない）状態を変えるディスパッチのあと、アプリの応答の
/// タイムアウト以内で最初に変化したフレーム。単なる参照で、このために
/// ターンより長く生きるタスクは作らない。
pub(crate) fn fill_app_responses(timings: &mut [ActionTiming], sh: &Shared) {
    let frames = sh.feed.latest(64);
    let limit = sh.cfg.app_response_timeout.as_secs_f64();
    for t in timings.iter_mut() {
        let real = matches!(t.via, Some(v) if !matches!(v, Via::DryRun | Via::Noop | Via::Overlay));
        let (Some(d), true, true, None) = (t.dispatched_t, t.mutating, real, t.app_response_t)
        else {
            continue;
        };
        if let Some(f) = frames
            .iter()
            .filter(|f| f.changed && f.t > d && f.t <= d + limit)
            .min_by(|a, b| a.t.total_cmp(&b.t))
        {
            t.app_response_t = Some(f.t);
            t.app_frame_seq = Some(f.seq);
        }
    }
}

/// 打った文が画面に出たときのフィードバックの終わり。
const TYPED_OK: &str = ": screen changed; verify text.";

/// 前のターンの文字入力がうまくいっただけで、ほかに伝えることがないか。エラー、拒否、
/// 割り込み、「まだ終わっていない」などは、どれもフィードバックを足すので false になる。
pub(crate) fn only_typed_ok(feedback: &[String]) -> bool {
    !feedback.is_empty() && feedback.iter().all(|f| f.ends_with(TYPED_OK))
}

/// 実行した `type` のあと、画面が変わったかをフィードバックにする。モデルは、打った
/// 文が画面で見えないと、同じ文をもう一度打つためである。判断は `app_response_t`
/// ([`fill_app_responses`] で埋めたもの)による。呼ぶ前に埋めておく。
pub(crate) fn typed_feedback(run: &mut Run, limit: std::time::Duration) {
    for i in std::mem::take(&mut run.typed_checks) {
        let Some(t) = run.timings.get(i) else {
            continue;
        };
        let line = cut(&one_line(&t.command), 80);
        let text = if t.app_response_t.is_some() {
            format!("{line}{TYPED_OK}")
        } else {
            format!(
                "{line}: no screen change in {:.1}s; check field before re-typing.",
                limit.as_secs_f64()
            )
        };
        run.feedback(text);
    }
}

/// 最後の操作への反応が画面に現れるまで、（時間を区切って）待つ。
/// 操作のあとに撮った変化したフレーム、または画面が変わっていないことを
/// 確認した、あとの 2 回のキャプチャ（目に見える効果のない操作で、
/// アプリ応答のタイムアウトをまるごと使い切らないため）。操作する実行でだけ
/// 行う。そうでなければ、画面は変わらない。呼び出し側は、これを stop と
/// interrupt のフラグと競わせる。
pub(crate) async fn settle(sh: &Shared, last_dispatch_t: Option<f64>) {
    let (true, Some(t)) = (sh.cfg.acts(), last_dispatch_t) else {
        return;
    };
    settle_until(
        sh,
        t,
        tokio::time::Instant::now() + sh.cfg.app_response_timeout,
    )
    .await;
}

/// 画面が落ち着くまで、最大 `max` 待つ。落ち着きは、最後の変化から
/// [`crate::chain::QUIET`] 以上たち、かつ変化なしの取得が [`crate::chain::QUIET_GRABS`] 回
/// 続くこと（取得の確認が得られないフィードでは時間だけ）。変化したフレームが来るたびに
/// 数え直す。小さな変化は変化に数えないので、時間と取得の両方を見る。操作中のウィンドウの
/// 外の動き（浮いているウィンドウ、隣の動画）も、`open` のあとを除いて数えない。
/// `await_first` が `Some(w)` なら、先に最初の変化を待つ（アプリの起動のように、反応が遅れて
/// 始まるもの）。`w` 内に来なければ、そこで待ちを終える。`None` なら最初の変化は待たない。
/// 待った時間（`max` を超えない）と、変化を見たかを返す。操作する実行でだけ使う。
/// 呼び出し側は、これを stop と interrupt のフラグと競わせる。
pub(crate) async fn settle_quiet(
    sh: &Shared,
    since: f64,
    max: std::time::Duration,
    await_first: Option<std::time::Duration>,
) -> crate::chain::Settled {
    let started = tokio::time::Instant::now();
    let deadline = started + max;
    let mut since = since;
    let mut changed_at = started;
    let mut saw_change = false;
    let mut grabs = 0usize;
    let mut last_grab: Option<f64> = None;
    let begun_t = sh.clock.now();
    loop {
        let now = tokio::time::Instant::now();
        let left = deadline.saturating_duration_since(now);
        if left.is_zero() {
            break;
        }
        let waiting_first = await_first.filter(|_| !saw_change);
        if let Some(window) = waiting_first
            && now.duration_since(started) >= window
        {
            break;
        }
        if waiting_first.is_none() {
            let grabbed = match sh.feed.verified_t() {
                None => true,
                Some(_) => grabs >= crate::chain::QUIET_GRABS,
            };
            if grabbed && now.duration_since(changed_at) >= crate::chain::QUIET {
                break;
            }
        }
        if let Some(v) = sh.feed.verified_t()
            && v > since
            && last_grab.is_none_or(|l| v > l)
        {
            grabs += 1;
            last_grab = Some(v);
        }
        let mut slice = left.min(FRESH_POLL);
        if let Some(window) = waiting_first {
            slice = slice.min(window.saturating_sub(now.duration_since(started)));
        }
        if let Some(f) = sh.feed.wait_change_after(since, slice).await {
            since = f.t;
            // 開いたアプリは、最前面に出るまで「操作中のウィンドウ」ではない。`open` のあと
            // (`await_first`)は、画面全体の変化を見る。
            if f.changed_in_focus || await_first.is_some() {
                saw_change = true;
                changed_at = tokio::time::Instant::now();
                grabs = 0;
                last_grab = None;
            } else {
                // 動いたのは、操作中のウィンドウの外だけ。待ち始めてからの取得なら、中は
                // 変わっていないと確かめたことになる。
                if f.t > begun_t && last_grab.is_none_or(|l| f.t > l) {
                    grabs += 1;
                    last_grab = Some(f.t);
                }
            }
        }
    }
    crate::chain::Settled {
        spent: started.elapsed().min(max),
        saw_change,
    }
}

/// 実行の最初のターンの前に、前の実行(別のタスク)がセッション時刻 `t` に送った入力への
/// 反応を待つ([`settle`] と同じ判断)。待つのは `t` からアプリの応答の時間切れまでで、
/// それより前の入力なら待たない。待ったあとは、`t` のあとの画面を写すフレームを
/// (同じ上限まで)待つ。操作する実行でだけ行う。呼び出し側は、これを stop と競わせる。
pub(crate) async fn settle_after_input(sh: &Shared, t: f64) {
    if !sh.cfg.acts() {
        return;
    }
    let limit = sh.cfg.app_response_timeout;
    let since = (sh.clock.now() - t).max(0.0);
    let Some(left) = std::time::Duration::try_from_secs_f64(since)
        .ok()
        .and_then(|since| limit.checked_sub(since))
        .filter(|left| !left.is_zero())
    else {
        return;
    };
    let deadline = tokio::time::Instant::now() + left;
    settle_until(sh, t, deadline).await;
    loop {
        if sh
            .feed
            .newest()
            .is_some_and(|f| shows_screen_after(sh, &f, t))
        {
            return;
        }
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            return;
        }
        let _ = sh.feed.wait_change_after(t, left.min(FRESH_POLL)).await;
    }
}

/// [`settle`] の本体。`deadline` まで待つ。
async fn settle_until(sh: &Shared, t: f64, deadline: tokio::time::Instant) {
    // `t` のあとで、操作中のウィンドウの中が変わっていないと最初に確かめた時刻。
    let mut first_unchanged: Option<f64> = None;
    let mut seen = t;
    loop {
        // 外だけが動いたフレーム(`seen`)も、中が変わっていないと確かめた取得である。
        let looked = sh.feed.verified_t().unwrap_or(seen).max(seen);
        if looked > t {
            match first_unchanged {
                Some(first) if looked > first => return,
                Some(_) => {}
                None => first_unchanged = Some(looked),
            }
        }
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            return;
        }
        if let Some(f) = sh.feed.wait_change_after(seen, left.min(FRESH_POLL)).await {
            if f.changed_in_focus {
                return;
            }
            seen = f.t;
        }
    }
}

/// `frame` が、セッション時刻 `t` のあとの画面を写していると分かっているか。
/// `t` のあとに撮った、またはそのあとのキャプチャで変化がないと
/// 確認された（`FrameFeed::verified_t`）。
pub(crate) fn shows_screen_after(sh: &Shared, frame: &Frame, t: f64) -> bool {
    frame.t > t || sh.feed.verified_t().is_some_and(|v| v > t)
}

/// [`fresh_frame`] が、キャプチャの検証時刻を見る間隔。
const FRESH_POLL: std::time::Duration = std::time::Duration::from_millis(50);

/// セッション時刻 `t` のあとの画面を写していると分かった時点の、最新のフレーム。
/// `t` のあとに撮ったフレーム、または `t` のあとにキャプチャが変化なしと
/// 確認した最新のフレーム（`FrameFeed::verified_t`）。待つのは最大でアプリ応答の
/// タイムアウトまで。その間にキャプチャが何も確認しなければ `None`。
/// 呼び出し側は、これを stop と interrupt のフラグと競わせる。
pub(crate) async fn fresh_frame(sh: &Shared, t: f64) -> Option<SharedFrame> {
    let deadline = tokio::time::Instant::now() + sh.cfg.app_response_timeout;
    loop {
        if let Some(f) = sh.feed.newest()
            && shows_screen_after(sh, &f, t)
        {
            return Some(f);
        }
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            return None;
        }
        let _ = sh.feed.wait_change_after(t, left.min(FRESH_POLL)).await;
    }
}
