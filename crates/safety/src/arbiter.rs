//! 操作の主導権がユーザーとエージェントのどちらにあるかを決める。
//!
//! arbiter は、listen-only のモニターが観測するすべての入力イベントを見る。
//! エージェント自身が送ったイベントにはタグが付いていて、無視する。それ以外は
//! すべてユーザーの操作として扱う。Esc の2回押しは実行全体を止め、それ以外の入力は
//! ユーザーが操作中であることを記録し、(drive モードでは)現在のターンを中断する。
//! 確認プロンプトが開いている間は、ユーザーのキー入力は回答であり、操作の引き継ぎ
//! ではない。

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

#[cfg(test)]
use vsa_types::InputDetail;
use vsa_types::{Activity, InputKind, InterruptFlag, Mode, ObservedInput, StopFlag, StopKey};

use crate::esc::EscDetector;

/// [`MOVE_WINDOW`] の間に何回マウス移動イベントが来たら、ユーザーの操作とみなすか。
/// トラックパッドに軽く触れただけなら1〜2回、マウスを握っていれば多数になる。
const MOVE_EVENTS: usize = 3;
/// 上の移動イベントが収まっていなければならない秒数。
const MOVE_WINDOW: f64 = 0.3;
/// [`MOVE_WINDOW`] の間にポインターが動いた道のりの合計(ポイント)が、これに届かなければ
/// 操作とみなさない。机やトラックパッドに手が触れただけの数ポイントの動きでも、移動
/// イベントは短い間に何回も来る(実際のログでは 0.01 秒に3回、合わせて数ポイント)。
/// 引き継ぐつもりで握ったマウスは、0.3 秒でこれより大きく動く。クリック、キー入力、
/// スクロールは、動いた距離によらずすぐに数える。
const MOVE_DISTANCE: f64 = 30.0;

/// ユーザーの入力が、実行中のターンに与える影響。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Takeover {
    /// ユーザーの入力でターンを中断する。ポインタとキーボードをユーザーと共有する
    /// live の drive モードが該当する。
    Interrupt,
    /// ユーザーの入力は記録するだけで、エージェントは続行する。background モードと
    /// guide モード(エージェントはポインタを共有しない)、およびすべてのドライラン
    /// (何も送らないので、ユーザー自身のキー入力でプレビューを止めてはならない)が該当する。
    Ignore,
}

impl Takeover {
    /// 実行ごとの引き継ぎポリシー。ユーザーの入力で中断するのは live の drive 実行だけ
    /// である。Esc の2回押しは、どの実行でも止める。
    pub fn for_mode(mode: Mode, live: bool) -> Self {
        match (mode, live) {
            (Mode::Drive, true) => Self::Interrupt,
            _ => Self::Ignore,
        }
    }
}

#[derive(Default)]
struct State {
    esc: EscDetector,
    /// 窓の中の移動イベントの時刻と、そのイベントで動いた距離(ポイント)。
    moves: VecDeque<(f64, f64)>,
    last_input: Option<Instant>,
    /// 現在開いている確認プロンプトの数。
    prompts: u32,
    /// これまでに観測したエージェント発のキーダウンの数。
    agent_keys: u64,
    /// 割り込みフラグを立てた入力の説明。ログに残すまで、最初のものを保つ。
    cause: Option<String>,
}

/// 開いている確認プロンプト。[`InputArbiter::open_prompt`] で開き、drop されるまで続く。
/// プロンプトが開いている間は、Esc 2回の kill switch 以外のユーザー入力は、中断も
/// 操作中の記録もしない。ユーザーは引き継いでいるのではなく、答えているためである。
pub struct PromptGuard<'a> {
    arbiter: &'a InputArbiter,
    agent_keys_at_open: u64,
}

impl PromptGuard<'_> {
    /// プロンプトを開いてから、エージェントがキーダウンを送ったときに true を返す。
    /// そのキーが端末に届いた可能性があるため、呼び出し側は回答を拒否しなければならない。
    pub fn agent_typed(&self) -> bool {
        self.arbiter.lock().agent_keys > self.agent_keys_at_open
    }
}

impl Drop for PromptGuard<'_> {
    fn drop(&mut self) {
        let mut st = self.arbiter.lock();
        st.prompts = st.prompts.saturating_sub(1);
    }
}

/// 観測した生の入力を、停止フラグ、中断フラグ、アイドルタイマーに変換する。
/// どのスレッドからでも呼べる。
pub struct InputArbiter {
    /// Esc が立てるフラグ。実行中のタスクのもので、複数のタスクを動かすフロントエンドが
    /// タスクごとに差し替える([`InputArbiter::set_stop`])。
    stop: Mutex<StopFlag>,
    interrupt: InterruptFlag,
    takeover: Takeover,
    stop_key: StopKey,
    stop_presses: AtomicU64,
    state: Mutex<State>,
}

impl InputArbiter {
    pub fn new(stop: StopFlag, interrupt: InterruptFlag, takeover: Takeover) -> Self {
        Self {
            stop: Mutex::new(stop),
            interrupt,
            takeover,
            stop_key: StopKey::EscTwice,
            stop_presses: AtomicU64::new(0),
            state: Mutex::new(State::default()),
        }
    }

    /// どの Escape パターンで止めるか。1秒以内の2回押し(デフォルト)か、1回押しか。
    /// 停止キーで止めた回数。タスクの合間も数える。
    pub fn stop_presses(&self) -> u64 {
        self.stop_presses.load(Ordering::SeqCst)
    }

    pub fn with_stop_key(mut self, key: StopKey) -> Self {
        self.stop_key = key;
        self
    }

    /// 以後 Esc が立てるフラグ(新しいタスクのもの)。
    pub fn set_stop(&self, stop: StopFlag) {
        *self.stop.lock().unwrap_or_else(|e| e.into_inner()) = stop;
    }

    /// 現時点で Esc が立てるフラグ。
    pub fn stop_flag(&self) -> StopFlag {
        self.stop.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 返されたガードが drop されるまで、確認プロンプトを開いた状態にする。
    /// プロンプトを表示する前に開くこと。
    pub fn open_prompt(&self) -> PromptGuard<'_> {
        let mut st = self.lock();
        st.prompts = st.prompts.saturating_add(1);
        PromptGuard {
            arbiter: self,
            agent_keys_at_open: st.agent_keys,
        }
    }

    /// 観測した入力イベントを1件渡す。
    pub fn handle(&self, input: ObservedInput) {
        self.handle_at(input, Instant::now());
    }

    fn handle_at(&self, input: ObservedInput, now: Instant) {
        let mut st = self.lock();
        if input.tagged {
            if input.kind == InputKind::KeyDown {
                st.agent_keys = st.agent_keys.saturating_add(1);
            }
            return;
        }
        let prompting = st.prompts > 0;

        if input.is_escape && input.kind == InputKind::KeyDown {
            let (stop, why) = match self.stop_key {
                StopKey::Esc => (true, "Esc pressed"),
                StopKey::EscTwice => (st.esc.on_escape(input.t), "Esc pressed twice"),
            };
            if stop {
                self.stop_presses.fetch_add(1, Ordering::SeqCst);
                self.stop_flag().trigger(why);
            }
            if prompting {
                return;
            }
            st.last_input = Some(now);
            if !stop && self.takeover == Takeover::Interrupt {
                self.interrupt_for(&mut st, &input, "Esc".to_owned());
            }
            return;
        }
        if prompting {
            return;
        }

        // active: 利用者が操作中であることを記録する(引き継ぎのあと、手が止まるまで待つ)。
        // interrupts: 実行中のターンを止める。小さな揺れは止めないが、操作中には数える
        let (active, interrupts, what) = match input.kind {
            InputKind::MouseMove => {
                while st
                    .moves
                    .front()
                    .is_some_and(|&(t, _)| input.t - t > MOVE_WINDOW)
                {
                    st.moves.pop_front();
                }
                let step = (input.detail.dx as f64).hypot(input.detail.dy as f64);
                st.moves
                    .push_back((input.t, if step.is_finite() { step } else { 0.0 }));
                let span = st.moves.front().map_or(0.0, |&(t, _)| input.t - t);
                let n = st.moves.len();
                let path: f64 = st.moves.iter().map(|&(_, d)| d).sum();
                let active = n >= MOVE_EVENTS;
                // 移動量を報告しない入力機器(どのイベントも 0)では、距離で判断できないので、
                // 回数だけで止める
                let far = path >= MOVE_DISTANCE || path == 0.0;
                (
                    active,
                    active && far,
                    format!("MouseMove x{n} {path:.0}pt in {span:.2}s"),
                )
            }
            InputKind::KeyDown
            | InputKind::MouseDown
            | InputKind::MouseDrag
            | InputKind::Scroll => (true, true, format!("{:?}", input.kind)),
        };
        if !active {
            return;
        }
        st.last_input = Some(now);
        if interrupts && self.takeover == Takeover::Interrupt {
            self.interrupt_for(&mut st, &input, what);
        }
    }

    /// 割り込みフラグを立て、まだ原因がなければ、その入力の説明を残す。
    fn interrupt_for(&self, st: &mut State, input: &ObservedInput, what: String) {
        if st.cause.is_none() {
            st.cause = Some(format!("{what} untagged {}", input.detail));
        }
        self.interrupt.set();
    }

    /// 最後に割り込みを立てた入力の説明。読むと消える。
    pub fn take_takeover_cause(&self) -> Option<String> {
        self.lock().cause.take()
    }

    fn idle_at(&self, now: Instant) -> Duration {
        let st = self.lock();
        match st.last_input {
            Some(t) => now.saturating_duration_since(t),
            None => Duration::MAX,
        }
    }
}

impl Activity for InputArbiter {
    fn idle_for(&self) -> Duration {
        self.idle_at(Instant::now())
    }

    fn take_takeover_cause(&self) -> Option<String> {
        InputArbiter::take_takeover_cause(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(kind: InputKind, t: f64) -> ObservedInput {
        ObservedInput {
            kind,
            is_escape: false,
            tagged: false,
            t,
            detail: InputDetail::default(),
        }
    }

    /// 手で握って動かしたくらいの移動(1回で 20 ポイント)。
    fn mv(t: f64) -> ObservedInput {
        nudge(t, 20, 0)
    }

    fn nudge(t: f64, dx: i64, dy: i64) -> ObservedInput {
        ObservedInput {
            detail: InputDetail {
                event_type: 5,
                dx,
                dy,
                ..InputDetail::default()
            },
            ..input(InputKind::MouseMove, t)
        }
    }

    fn esc(t: f64) -> ObservedInput {
        ObservedInput {
            kind: InputKind::KeyDown,
            is_escape: true,
            tagged: false,
            t,
            detail: InputDetail::default(),
        }
    }

    #[test]
    fn the_input_that_interrupted_is_kept_for_the_log() {
        let (a, _, intr) = arbiter(Takeover::Interrupt);
        assert_eq!(a.take_takeover_cause(), None);
        let detail = InputDetail {
            event_type: 1,
            named_key: None,
            source_pid: 0,
            source_state: 1,
            dx: 0,
            dy: 0,
        };
        a.handle(ObservedInput {
            detail,
            ..input(InputKind::MouseDown, 1.0)
        });
        assert!(intr.is_set());
        // 2 つ目は、最初の原因を上書きしない。
        a.handle(input(InputKind::KeyDown, 1.1));
        assert_eq!(
            a.take_takeover_cause().as_deref(),
            Some("MouseDown untagged event_type=1 src_pid=0 src_state=1 dx=0 dy=0")
        );
        assert_eq!(a.take_takeover_cause(), None);
        // ポインターの移動は、数えた回数と時間も残す。
        intr.clear();
        for (i, t) in [2.0, 2.1, 2.2].into_iter().enumerate() {
            a.handle(ObservedInput {
                detail: InputDetail {
                    event_type: 5,
                    dx: (i as i64 + 1) * 10,
                    ..InputDetail::default()
                },
                ..input(InputKind::MouseMove, t)
            });
        }
        let cause = a.take_takeover_cause().unwrap_or_default();
        assert!(
            cause.starts_with("MouseMove x3 60pt in 0.20s untagged event_type=5"),
            "{cause}"
        );
        assert!(cause.ends_with("dx=30 dy=0"), "{cause}");
    }

    fn arbiter(takeover: Takeover) -> (InputArbiter, StopFlag, InterruptFlag) {
        let stop = StopFlag::new();
        let interrupt = InterruptFlag::new();
        (
            InputArbiter::new(stop.clone(), interrupt.clone(), takeover),
            stop,
            interrupt,
        )
    }

    #[test]
    fn tagged_events_are_ignored_entirely() {
        let (a, stop, intr) = arbiter(Takeover::Interrupt);
        let t0 = Instant::now();
        for (i, kind) in [
            InputKind::KeyDown,
            InputKind::MouseDown,
            InputKind::Scroll,
            InputKind::MouseDrag,
        ]
        .into_iter()
        .enumerate()
        {
            a.handle_at(
                ObservedInput {
                    tagged: true,
                    ..input(kind, i as f64)
                },
                t0,
            );
        }
        a.handle_at(
            ObservedInput {
                tagged: true,
                ..esc(1.0)
            },
            t0,
        );
        a.handle_at(
            ObservedInput {
                tagged: true,
                ..esc(1.1)
            },
            t0,
        );
        assert!(!stop.is_stopped());
        assert!(!intr.is_set());
        assert_eq!(a.idle_at(t0), Duration::MAX);
    }

    #[test]
    fn tagged_escapes_do_not_pair_with_user_escape() {
        let (a, stop, _) = arbiter(Takeover::Interrupt);
        a.handle(ObservedInput {
            tagged: true,
            ..esc(1.0)
        });
        a.handle(esc(1.2));
        assert!(!stop.is_stopped());
    }

    #[test]
    fn esc_twice_stops_with_reason() {
        let (a, stop, _) = arbiter(Takeover::Ignore);
        a.handle(esc(1.0));
        assert!(!stop.is_stopped());
        a.handle(esc(1.5));
        assert!(stop.is_stopped());
        assert_eq!(stop.reason().as_deref(), Some("Esc pressed twice"));
    }

    #[test]
    fn a_single_esc_stops_with_the_esc_stop_key() {
        let stop = StopFlag::new();
        let intr = InterruptFlag::new();
        let a = InputArbiter::new(stop.clone(), intr.clone(), Takeover::Interrupt)
            .with_stop_key(StopKey::Esc);
        a.handle(ObservedInput {
            tagged: true,
            ..esc(0.5)
        });
        assert!(!stop.is_stopped(), "the agent's own Esc never stops");
        assert_eq!(a.stop_presses(), 0);
        a.handle(esc(1.0));
        assert!(stop.is_stopped());
        assert_eq!(stop.reason().as_deref(), Some("Esc pressed"));
        assert!(!intr.is_set(), "a stop is not a takeover");
        // もう止まっていても(指示の合間でも)、押したことは数える。
        a.handle(esc(2.0));
        assert_eq!(a.stop_presses(), 2);
    }

    #[test]
    fn a_swapped_stop_flag_gets_the_next_stop() {
        let (a, first, _) = arbiter(Takeover::Ignore);
        a.handle(esc(1.0));
        a.handle(esc(1.2));
        assert!(first.is_stopped());
        let second = StopFlag::new();
        a.set_stop(second.clone());
        assert!(!a.stop_flag().is_stopped());
        a.handle(esc(5.0));
        a.handle(esc(5.3));
        assert!(second.is_stopped());
    }

    #[test]
    fn esc_twice_too_slowly_does_not_stop() {
        let (a, stop, _) = arbiter(Takeover::Interrupt);
        a.handle(esc(1.0));
        a.handle(esc(2.5));
        assert!(!stop.is_stopped());
    }

    #[test]
    fn esc_key_up_style_events_are_not_escapes() {
        // `is_escape` はキーダウンのときだけ意味を持つ。
        let (a, stop, _) = arbiter(Takeover::Ignore);
        a.handle(ObservedInput {
            kind: InputKind::MouseDown,
            is_escape: true,
            tagged: false,
            t: 1.0,
            detail: InputDetail::default(),
        });
        a.handle(ObservedInput {
            kind: InputKind::MouseDown,
            is_escape: true,
            tagged: false,
            t: 1.1,
            detail: InputDetail::default(),
        });
        assert!(!stop.is_stopped());
    }

    #[test]
    fn user_events_interrupt_when_takeover_is_interrupt() {
        for kind in [
            InputKind::KeyDown,
            InputKind::MouseDown,
            InputKind::MouseDrag,
            InputKind::Scroll,
        ] {
            let (a, _, intr) = arbiter(Takeover::Interrupt);
            a.handle(input(kind, 1.0));
            assert!(intr.is_set(), "{kind:?}");
            assert!(a.idle_for() < Duration::from_secs(5));
        }
    }

    #[test]
    fn first_escape_counts_as_user_input() {
        let (a, _, intr) = arbiter(Takeover::Interrupt);
        a.handle(esc(1.0));
        assert!(intr.is_set());
        assert!(a.idle_for() < Duration::from_secs(5));
    }

    #[test]
    fn ignore_takeover_records_activity_but_never_interrupts() {
        let (a, stop, intr) = arbiter(Takeover::Ignore);
        a.handle(input(InputKind::KeyDown, 1.0));
        a.handle(input(InputKind::MouseDown, 1.1));
        a.handle(esc(1.2));
        assert!(!intr.is_set());
        assert!(!stop.is_stopped());
        assert!(a.idle_for() < Duration::from_secs(5));
    }

    #[test]
    fn esc_twice_still_stops_under_ignore() {
        let (a, stop, intr) = arbiter(Takeover::Ignore);
        a.handle(esc(1.0));
        a.handle(esc(1.1));
        assert!(stop.is_stopped());
        assert!(!intr.is_set());
    }

    #[test]
    fn pointer_drift_is_tolerated() {
        let (a, _, intr) = arbiter(Takeover::Interrupt);
        a.handle(mv(1.0));
        a.handle(mv(1.1));
        assert!(!intr.is_set());
        assert_eq!(a.idle_for(), Duration::MAX, "drift is not activity");
    }

    #[test]
    fn a_small_nudge_does_not_interrupt_however_many_events_it_sends() {
        let (a, _, intr) = arbiter(Takeover::Interrupt);
        // 実際のログの形: 0.01 秒に3回、最後の1回が dx=6 dy=-4
        a.handle(nudge(1.000, 1, 0));
        a.handle(nudge(1.005, 2, -1));
        a.handle(nudge(1.010, 6, -4));
        assert!(!intr.is_set());
        // 止めはしないが、操作中には数える(引き継ぎのあと、手が止まるまで待つため)
        assert!(
            a.idle_for() < Duration::from_secs(5),
            "a nudge is still activity"
        );
        // 窓の中で合わせて 30 ポイント動けば、操作とみなす
        a.handle(nudge(1.05, 12, 16));
        a.handle(nudge(1.10, 9, 12));
        assert!(intr.is_set());
    }

    #[test]
    fn devices_that_report_no_distance_interrupt_by_count_as_before() {
        let (a, _, intr) = arbiter(Takeover::Interrupt);
        a.handle(input(InputKind::MouseMove, 1.0));
        a.handle(input(InputKind::MouseMove, 1.05));
        assert!(!intr.is_set());
        a.handle(input(InputKind::MouseMove, 1.1));
        assert!(intr.is_set());
    }

    #[test]
    fn slow_deliberate_moves_keep_the_user_active_without_interrupting() {
        // 引き継いだ利用者が、ポインターを 0.3 秒に 15 ポイントほどで合わせている
        let (a, _, intr) = arbiter(Takeover::Interrupt);
        for t in [1.0, 1.1, 1.2] {
            a.handle(nudge(t, 5, 0));
        }
        assert!(!intr.is_set());
        assert!(a.idle_for() < Duration::from_secs(5));
    }

    #[test]
    fn three_moves_within_window_count() {
        let (a, _, intr) = arbiter(Takeover::Interrupt);
        a.handle(mv(1.0));
        a.handle(mv(1.15));
        assert!(!intr.is_set());
        a.handle(mv(1.28));
        assert!(intr.is_set());
        assert!(a.idle_for() < Duration::from_secs(5));
    }

    #[test]
    fn moves_spread_beyond_window_do_not_count() {
        let (a, _, intr) = arbiter(Takeover::Interrupt);
        for t in [1.0, 1.2, 1.4, 1.6, 2.0, 2.5] {
            a.handle(mv(t));
        }
        assert!(!intr.is_set());
        // ぎりぎり範囲外: 1回目と3回目は0.31秒離れている。
        a.handle(mv(10.0));
        a.handle(mv(10.15));
        a.handle(mv(10.31));
        assert!(!intr.is_set());
    }

    #[test]
    fn a_click_counts_at_once_even_after_drift() {
        let (a, _, intr) = arbiter(Takeover::Interrupt);
        a.handle(mv(1.0));
        assert!(!intr.is_set());
        a.handle(input(InputKind::MouseDown, 1.05));
        assert!(intr.is_set());
    }

    #[test]
    fn moves_under_ignore_do_not_interrupt_but_record_activity() {
        let (a, _, intr) = arbiter(Takeover::Ignore);
        for t in [1.0, 1.1, 1.2] {
            a.handle(mv(t));
        }
        assert!(!intr.is_set());
        assert!(a.idle_for() < Duration::from_secs(5));
    }

    #[test]
    fn idle_for_tracks_time_since_last_counted_input() {
        let (a, _, _) = arbiter(Takeover::Interrupt);
        assert_eq!(a.idle_at(Instant::now()), Duration::MAX);
        let t0 = Instant::now();
        a.handle_at(input(InputKind::KeyDown, 1.0), t0);
        assert_eq!(a.idle_at(t0), Duration::ZERO);
        assert_eq!(
            a.idle_at(t0 + Duration::from_millis(1500)),
            Duration::from_millis(1500)
        );
        a.handle_at(input(InputKind::Scroll, 3.0), t0 + Duration::from_secs(2));
        assert_eq!(
            a.idle_at(t0 + Duration::from_secs(3)),
            Duration::from_secs(1)
        );
    }

    #[test]
    fn only_a_live_drive_run_is_interrupted_by_the_user() {
        assert_eq!(Takeover::for_mode(Mode::Drive, true), Takeover::Interrupt);
        assert_eq!(Takeover::for_mode(Mode::Drive, false), Takeover::Ignore);
        for live in [true, false] {
            assert_eq!(Takeover::for_mode(Mode::Background, live), Takeover::Ignore);
            assert_eq!(Takeover::for_mode(Mode::Guide, live), Takeover::Ignore);
        }
    }

    #[test]
    fn answering_a_prompt_is_not_a_takeover() {
        let (a, stop, intr) = arbiter(Takeover::Interrupt);
        let t0 = Instant::now();
        {
            let _prompt = a.open_prompt();
            for (i, kind) in [
                InputKind::MouseDown,
                InputKind::KeyDown,
                InputKind::KeyDown,
                InputKind::Scroll,
            ]
            .into_iter()
            .enumerate()
            {
                a.handle_at(input(kind, 1.0 + i as f64 * 0.01), t0);
            }
            for t in [2.0, 2.05, 2.1] {
                a.handle_at(input(InputKind::MouseMove, t), t0);
            }
            a.handle_at(esc(3.0), t0);
            assert!(!intr.is_set());
            assert!(!stop.is_stopped());
            assert_eq!(a.idle_at(t0), Duration::MAX);
            // プロンプトが開いていても kill switch は効く。
            a.handle_at(esc(3.2), t0);
            assert!(stop.is_stopped());
        }
        // 閉じたので、入力は元どおり中断を起こす。
        a.handle_at(input(InputKind::KeyDown, 5.0), t0);
        assert!(intr.is_set());
    }

    #[test]
    fn agent_keys_during_a_prompt_are_reported() {
        let (a, _, intr) = arbiter(Takeover::Interrupt);
        let tagged = |kind, t| ObservedInput {
            tagged: true,
            ..input(kind, t)
        };
        // プロンプトを開く前のエージェントのキーは数えない。
        a.handle(tagged(InputKind::KeyDown, 0.5));
        let prompt = a.open_prompt();
        assert!(!prompt.agent_typed());
        a.handle(tagged(InputKind::MouseDown, 1.0));
        assert!(!prompt.agent_typed(), "only keys reach the terminal");
        a.handle(tagged(InputKind::KeyDown, 1.1));
        assert!(prompt.agent_typed());
        assert!(!intr.is_set());
        drop(prompt);
        assert!(!a.open_prompt().agent_typed());
    }

    #[test]
    fn nested_prompts_stay_open_until_the_last_closes() {
        let (a, _, intr) = arbiter(Takeover::Interrupt);
        let first = a.open_prompt();
        let second = a.open_prompt();
        drop(first);
        a.handle(input(InputKind::KeyDown, 1.0));
        assert!(!intr.is_set());
        drop(second);
        a.handle(input(InputKind::KeyDown, 2.0));
        assert!(intr.is_set());
    }

    #[test]
    fn arbiter_is_usable_as_activity_trait_object() {
        let (a, _, _) = arbiter(Takeover::Interrupt);
        let act: &dyn Activity = &a;
        assert_eq!(act.idle_for(), Duration::MAX);
    }
}
