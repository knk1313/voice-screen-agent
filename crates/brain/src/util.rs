//! 小さな補助。タスクのガード、締め切り、コマンドと要素に関する純粋なロジック。

use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde_json::json;
use tokio::sync::{Notify, watch};
use tokio::task::{JoinError, JoinHandle};
use tokio::time::{Instant, sleep_until};
use vsa_types::limits::MAX_LABEL_CHARS;
use vsa_types::{
    Command, CommandSink, Element, ElementTable, EventLog, GlobalPoint, InterruptFlag, Mapping,
    ParsedCommand, Point, Presenter, StopFlag, quote,
};

use crate::log::kinds;

/// ハンドルを drop すると中止される、spawn したタスク。キャンセルされた
/// ターンの裏で、評価が走り続けることはない。
pub(crate) struct AbortOnDrop<T>(JoinHandle<T>);

impl<T: Send + 'static> AbortOnDrop<T> {
    pub(crate) fn spawn<F>(fut: F) -> Self
    where
        F: Future<Output = T> + Send + 'static,
    {
        Self(tokio::spawn(fut))
    }

    pub(crate) async fn join(mut self) -> Result<T, JoinError> {
        self.wait().await
    }

    /// 終わるまで待つ。結果を受け取ったあとに、もう一度呼んではならない。
    pub(crate) async fn wait(&mut self) -> Result<T, JoinError> {
        (&mut self.0).await
    }
}

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// 「この返信の残りは実行されない」。ディスパッチャ（画面が動いた、`open` が
/// 実行された、エージェントが操作してはならない）か、プロデューサー（返信が
/// 失敗した）が立てる。キューのコマンドは捨てられ、プロデューサーは、
/// 最後まで読むのではなく、立った時点で返信を読むのをやめる。
pub(crate) struct Abort(watch::Sender<bool>);

impl Default for Abort {
    fn default() -> Self {
        Self(watch::Sender::new(false))
    }
}

impl Abort {
    pub(crate) fn set(&self) {
        self.0.send_replace(true);
    }

    pub(crate) fn is_set(&self) -> bool {
        *self.0.borrow()
    }

    /// 返信が中止されると解決する（すでに中止されていれば、すぐに解決する）。
    pub(crate) async fn wait(&self) {
        let mut rx = self.0.subscribe();
        let _ = rx.wait_for(|aborted| *aborted).await;
    }
}

/// 離した入力を報告する先。ログには常に、presenter には実行が live の
/// ときだけ（release が OS に届くのは、そのときだけ）。
#[derive(Clone)]
pub(crate) struct ReleaseReport {
    pub log: Arc<dyn EventLog>,
    pub presenter: Arc<dyn Presenter>,
    pub live: bool,
}

/// 実行が持つシンクへのハンドル。実行がどう終わっても（実行の future が
/// drop されたときも）、押されているキーとボタンを離す。
pub(crate) struct SinkGuard<'a> {
    sink: &'a mut dyn CommandSink,
    report: ReleaseReport,
}

impl<'a> SinkGuard<'a> {
    pub(crate) fn new(sink: &'a mut dyn CommandSink, report: ReleaseReport) -> Self {
        Self { sink, report }
    }

    pub(crate) fn sink(&mut self) -> &mut dyn CommandSink {
        &mut *self.sink
    }

    /// 押されているものをすべて離し、何を離したかを報告する。
    pub(crate) fn release(&mut self) {
        release(&mut *self.sink, &self.report);
    }
}

/// `sink` が押しているものをすべて離し、何を離したかを報告する（何も
/// 押されていなければ何も報告しないので、2 回呼んでも害はない）。報告先は
/// ログと、live の実行なら [`Presenter::released`]。
pub(crate) fn release(sink: &mut dyn CommandSink, report: &ReleaseReport) {
    let events = sink.release_all();
    if !events.is_empty() {
        let shown: Vec<String> = events.iter().map(ToString::to_string).collect();
        report
            .log
            .event(kinds::RELEASED, json!({ "events": shown }));
        if report.live {
            report.presenter.released(&events);
        }
    }
}

/// 確認へのユーザーの答えを待っていた時間。実行の時間予算には
/// 数えない。締め切りはその分だけ後ろにずれ、プロンプトが開いている間は
/// 締め切りが過ぎることはない。
#[derive(Default)]
pub(crate) struct Pauses {
    state: Mutex<PauseState>,
    changed: Notify,
}

#[derive(Default)]
struct PauseState {
    total: Duration,
    open_since: Option<Instant>,
}

impl Pauses {
    fn state(&self) -> MutexGuard<'_, PauseState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 前の実行の一時停止を忘れる。
    pub(crate) fn reset(&self) {
        *self.state() = PauseState::default();
        self.changed.notify_waiters();
    }

    /// プロンプトが開く。ガードが drop されると閉じる（プロンプトが
    /// 放棄されたときも）。閉じたときに、開いていた時間を返す。
    pub(crate) fn begin(&self) -> PauseGuard<'_> {
        let now = Instant::now();
        self.state().open_since = Some(now);
        self.changed.notify_waiters();
        PauseGuard { pauses: self }
    }

    /// ここまでの一時停止の分だけ後ろにずらした `base`。プロンプトが開いている間は `None`。
    fn deadline(&self, base: Instant) -> Option<Instant> {
        let st = self.state();
        if st.open_since.is_some() {
            return None;
        }
        Some(base.checked_add(st.total).unwrap_or(base))
    }

    /// 終わった一時停止の分だけ後ろにずらした `base`。
    pub(crate) fn moved(&self, base: Instant) -> Instant {
        let total = self.state().total;
        base.checked_add(total).unwrap_or(base)
    }

    /// （ずらした）締め切りが過ぎていて、プロンプトも開いていなければ true。
    pub(crate) fn passed(&self, base: Instant) -> bool {
        self.deadline(base).is_some_and(|d| Instant::now() >= d)
    }
}

/// 開いているプロンプト。[`Pauses::begin`] から drop されるまで。
pub(crate) struct PauseGuard<'a> {
    pauses: &'a Pauses,
}

impl Drop for PauseGuard<'_> {
    fn drop(&mut self) {
        {
            let mut st = self.pauses.state();
            if let Some(since) = st.open_since.take() {
                st.total = st.total.saturating_add(since.elapsed());
            }
        }
        self.pauses.changed.notify_waiters();
    }
}

/// `fut`。実行の締め切り（`base` を、プロンプトで過ごした時間だけ
/// ずらしたもの）が過ぎたら `Err(())`。締め切りと、プロンプトの
/// 開閉で起こされる。ポーリングはしない。
pub(crate) async fn until_deadline<F: Future>(
    pauses: &Pauses,
    base: Instant,
    fut: F,
) -> Result<F::Output, ()> {
    tokio::pin!(fut);
    loop {
        let changed = pauses.changed.notified();
        tokio::pin!(changed);
        changed.as_mut().enable();
        match pauses.deadline(base) {
            None => {
                tokio::select! {
                    biased;
                    v = &mut fut => return Ok(v),
                    () = &mut changed => {}
                }
            }
            Some(end) => {
                tokio::select! {
                    biased;
                    v = &mut fut => return Ok(v),
                    () = &mut changed => {}
                    () = sleep_until(end) => {
                        if pauses.passed(base) {
                            return Err(());
                        }
                    }
                }
            }
        }
    }
}

/// kill switch が作動するか、ユーザーが操作を取り戻すと解決する。
/// フラグ自身で起こされる。ポーリングはしない。
pub(crate) async fn halted(stop: &StopFlag, interrupt: &InterruptFlag) {
    tokio::select! {
        () = stop.stopped() => {}
        () = interrupt.wait_set() => {}
    }
}

/// `item` を追加し、新しいほうから `cap` 個だけ残す。
pub(crate) fn push_capped<T>(items: &mut Vec<T>, item: T, cap: usize) {
    items.push(item);
    if items.len() > cap {
        let extra = items.len() - cap;
        items.drain(..extra);
    }
}

/// 1 行にした `text`。改行とその他の制御文字は空白になる。画面やモデル由来の
/// テキストが、新しいプロンプトの行を始めること（たとえば `Feedback:` の
/// 行を偽造すること）はできない。
pub(crate) fn one_line(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
                ' '
            } else {
                c
            }
        })
        .collect()
}

impl Drop for SinkGuard<'_> {
    fn drop(&mut self) {
        self.release();
    }
}

/// `now + d`。オーバーフローせず、遠い未来に飽和させる。
pub(crate) fn deadline_after(d: Duration) -> Instant {
    let now = Instant::now();
    now.checked_add(d)
        .or_else(|| now.checked_add(Duration::from_secs(365 * 24 * 3600)))
        .unwrap_or(now)
}

/// 秒数を duration にする。負の値と非数は 0 にする。
pub(crate) fn secs(s: f64) -> Duration {
    Duration::try_from_secs_f64(s).unwrap_or(Duration::ZERO)
}

/// `AXButton` -> `button`、`AXTextField` -> `textfield`。
pub(crate) fn role_name(role: &str) -> String {
    let r = role.strip_prefix("AX").unwrap_or(role).to_lowercase();
    if r.is_empty() {
        "element".to_owned()
    } else {
        r
    }
}

/// 先頭の `n` 文字。
pub(crate) fn cut(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// `n` 文字に収める。超えるときは `n - 1` 文字に「…」を付ける。
pub(crate) fn shorten(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_owned();
    }
    let mut out: String = s.chars().take(n.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// 要素の名前（前後の空白は除く）。名前があるときだけ。
pub(crate) fn element_name(el: &Element) -> Option<&str> {
    el.name.as_deref().map(str::trim).filter(|n| !n.is_empty())
}

/// `button "Send"`。role と名前（長さを制限）で、プロンプトと gate のため。
/// アプリのテキストなので、呼び出し側は信頼できないものとして扱う。
pub(crate) fn describe_element(el: &Element, max_name: usize) -> String {
    match element_name(el) {
        Some(name) => format!("{} {}", role_name(&el.role), quote(&cut(name, max_name))),
        None => role_name(&el.role),
    }
}

/// このターンのテーブルにある要素の上の `point X Y` は `point #N` になる。
/// オーバーレイは、モデルの推測ではなく、要素そのものを指す。
/// その点の下で最小の要素が選ばれる。なければ、行はそのまま。
pub(crate) fn snap_point(cmd: ParsedCommand, table: Option<&ElementTable>) -> ParsedCommand {
    let (Command::PointAt { at, label }, Some(table)) = (&cmd.command, table) else {
        return cmd;
    };
    let hit = table
        .elements
        .iter()
        .filter(|e| e.rect.contains(*at))
        .min_by_key(|e| (e.rect.area(), e.id));
    let Some(el) = hit else {
        return cmd;
    };
    let command = Command::PointElement {
        id: el.id,
        label: label.clone(),
    };
    ParsedCommand {
        line: command.to_string(),
        source: Some(cmd.as_written().to_owned()),
        command,
        index: cmd.index,
    }
}

/// `point #N` で表示するラベル。モデルのものがあればそれ、なければ要素の名前。
pub(crate) fn point_label(label: Option<&str>, el: &Element) -> String {
    match label {
        Some(l) if !l.is_empty() => l.to_owned(),
        _ => element_name(el)
            .map(|n| cut(n, MAX_LABEL_CHARS))
            .unwrap_or_default(),
    }
}

/// 最前面のアプリではなく、システムが扱うショートカット。
const GLOBAL_COMBOS: &[&[&str]] = &[
    &["cmd", "space"],
    &["cmd", "option", "space"],
    &["control", "space"],
    &["cmd", "tab"],
    &["cmd", "shift", "tab"],
];

/// cmd+space のようなシステム全体のショートカットの `press` なら true。
pub(crate) fn global_shortcut(cmd: &Command) -> bool {
    GLOBAL_COMBOS.iter().any(|combo| cmd.is_combo(combo))
}

/// ポインタのコマンドが作用する場所。フレームのピクセルで表す。
pub(crate) fn pointer_target(cmd: &Command) -> Option<Point> {
    match cmd {
        Command::Move { at }
        | Command::Click { at, .. }
        | Command::Double { at }
        | Command::Scroll { at, .. } => Some(*at),
        Command::Drag { from, .. } => Some(*from),
        _ => None,
    }
}

/// ピクセル `p` の左上の角を、グローバルなポイントで表したもの
/// （`to_global` はピクセルの中心を返す）。
pub(crate) fn corner(m: &Mapping, p: Point) -> GlobalPoint {
    let c = m.to_global(p);
    let (hx, hy) = m.scale_delta(0.5, 0.5);
    GlobalPoint::new(c.x - hx, c.y - hy)
}

/// `front`（最前面のアプリの名前）は、`open "opened"` が求めたものか。
/// ゆるく判定する。"Chrome" は "Google Chrome" に一致し、フォルダは Finder で開く。
pub(crate) fn same_app(opened: &str, front: &str) -> bool {
    let norm = |s: &str| {
        let s = s.trim().to_lowercase();
        s.strip_suffix(".app").unwrap_or(&s).trim().to_owned()
    };
    let (a, b) = (norm(opened), norm(front));
    !a.is_empty() && !b.is_empty() && (a.contains(&b) || b.contains(&a) || b == "finder")
}

/// 今日の日付(ローカルの時刻、`2026-12-17 Thu`)。読めなければ `None`。
pub(crate) fn local_date() -> Option<String> {
    #[cfg(unix)]
    {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?;
        let secs = libc::time_t::try_from(now.as_secs()).ok()?;
        // SAFETY: `tm` はゼロで初期化した値で、`localtime_r` は `secs` から埋める
        // だけである。戻り値が null なら失敗として扱う。
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        let ok = unsafe { !libc::localtime_r(&secs, &mut tm).is_null() };
        if !ok {
            return None;
        }
        const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
        let day = DAYS.get(usize::try_from(tm.tm_wday).ok()?)?;
        Some(format!(
            "{:04}-{:02}-{:02} {day}",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday
        ))
    }
    #[cfg(not(unix))]
    {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vsa_grammar::keys::parse_combo;
    use vsa_types::Rect;

    fn press(combo: &str) -> Command {
        Command::Press {
            keys: parse_combo(combo).unwrap_or_default(),
        }
    }

    #[test]
    fn shorten_keeps_short_text_and_marks_the_cut_with_an_ellipsis() {
        assert_eq!(shorten("abc", 3), "abc");
        assert_eq!(shorten("abcd", 3), "ab…");
        assert_eq!(shorten("日本語のラベル", 4), "日本語…");
        assert_eq!(shorten("abc", 0), "…");
        assert_eq!(shorten("", 0), "");
    }

    #[test]
    fn global_shortcuts_match_whole_combos_only() {
        assert!(global_shortcut(&press("cmd+space")));
        assert!(global_shortcut(&press("rightcmd+space")));
        assert!(global_shortcut(&press("cmd+shift+tab")));
        assert!(global_shortcut(&press("ctrl+space")));
        assert!(!global_shortcut(&press("cmd+t")));
        assert!(!global_shortcut(&press("tab")));
        assert!(!global_shortcut(&press("cmd+shift+space")));
    }

    fn el(id: u32, rect: Rect, name: Option<&str>) -> Element {
        Element {
            id,
            role: "AXButton".to_owned(),
            name: name.map(str::to_owned),
            value: None,
            enabled: true,
            rect,
            front: true,
        }
    }

    #[test]
    fn point_snaps_to_the_smallest_element_under_it() {
        let table = ElementTable {
            table_id: 1,
            frame_seq: 1,
            width: 800,
            height: 600,
            elements: vec![
                el(1, Rect::new(0, 0, 400, 300), Some("Pane")),
                el(2, Rect::new(90, 90, 40, 20), Some("OK")),
            ],
            truncated: false,
            focused: None,
        };
        let parsed = |line: &str| match vsa_grammar::parse_line(
            line,
            0,
            &vsa_grammar::ParserConfig::pixels(800, 600),
        ) {
            Some(vsa_types::Parsed::Command(c)) => c,
            other => panic!("{other:?}"),
        };
        let snapped = snap_point(parsed("point 100 95"), Some(&table));
        assert_eq!(
            snapped.command,
            Command::PointElement { id: 2, label: None }
        );
        assert_eq!(snapped.line, "point #2");
        assert_eq!(snapped.as_written(), "point 100 95");
        let labelled = snap_point(parsed("point 100 95 \"Here\""), Some(&table));
        assert_eq!(labelled.line, "point #2 \"Here\"");
        let miss = snap_point(parsed("point 700 500"), Some(&table));
        assert_eq!(miss.line, "point 700 500");
        assert_eq!(point_label(None, &table.elements[1]), "OK");
        assert_eq!(point_label(Some("Here"), &table.elements[1]), "Here");
    }

    #[test]
    fn roles_and_descriptions() {
        assert_eq!(role_name("AXTextField"), "textfield");
        assert_eq!(role_name(""), "element");
        let e = el(3, Rect::new(0, 0, 1, 1), Some("Send \"now\""));
        assert_eq!(describe_element(&e, 80), "button \"Send \\\"now\\\"\"");
        assert_eq!(
            describe_element(&el(4, Rect::new(0, 0, 1, 1), None), 80),
            "button"
        );
    }

    #[test]
    fn same_app_is_loose() {
        assert!(same_app("Chrome", "Google Chrome"));
        assert!(same_app("Notes.app", "notes"));
        assert!(same_app("Downloads", "Finder"));
        assert!(!same_app("Safari", "Mail"));
        assert!(!same_app("", "Mail"));
        // 最前面の名前は、翻訳された表示名に bundle の名前を添えて届く
        assert!(same_app("Calendar", "Calendar (カレンダー)"));
        assert!(same_app("カレンダー", "Calendar (カレンダー)"));
        assert!(!same_app("Mail", "Calendar (カレンダー)"));
    }

    #[tokio::test(start_paused = true)]
    async fn time_at_a_prompt_moves_the_deadline() {
        let pauses = Pauses::default();
        let base = Instant::now() + Duration::from_secs(2);
        let work = async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let guard = pauses.begin();
            // 締め切りを過ぎても開いているプロンプトは、実行を終わらせない。
            tokio::time::sleep(Duration::from_secs(5)).await;
            drop(guard);
            tokio::time::sleep(Duration::from_millis(900)).await;
            "finished"
        };
        assert_eq!(until_deadline(&pauses, base, work).await, Ok("finished"));
        // ずらした締め切りも、それを過ぎて動き続ける作業は引き続き終わらせる。
        let late = until_deadline(&pauses, base, tokio::time::sleep(Duration::from_secs(60)));
        assert_eq!(late.await, Err(()));
        assert!(pauses.passed(base));
        pauses.reset();
    }

    #[test]
    fn secs_never_panics() {
        assert_eq!(secs(-1.0), Duration::ZERO);
        assert_eq!(secs(f64::NAN), Duration::ZERO);
        assert_eq!(secs(1.5), Duration::from_millis(1500));
        let _ = deadline_after(Duration::MAX);
    }
}
