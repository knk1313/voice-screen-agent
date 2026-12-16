//! 実行 1 回の「時間がどこへ行ったか」の内訳。実行の終わりに `run_summary` として
//! ログへ書き、`vsa replay` は同じ計算で古いログの実行も読む。
//!
//! 画面の文字や入力した文字は持たない(数字だけ)。知らない値は `None`(JSON では
//! `null`)で、0 とは区別する。新しい形式のログ(`run_done` に `done_check_ms` が
//! ある)では、書かれないカウンタ(wait、自動の待ち、確認の時間)は 0 と数える。

use serde_json::{Value, json};

use crate::log::kinds;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RunStats {
    pub total_ms: Option<f64>,
    pub turns: Option<u32>,
    pub commands: Option<u32>,
    /// プランナーのモデルが、リクエストから最初のテキストまでにかけた時間の合計と平均。
    pub ttft_sum_ms: Option<f64>,
    pub ttft_avg_ms: Option<f64>,
    /// decider の呼び出しにかかった時間の合計(質問を並行して聞いた分は長いほう)。
    pub decider_ms: Option<f64>,
    /// `done` の確認にかかった時間の合計。
    pub done_check_ms: Option<f64>,
    /// 最初にモデルへの接続を開くのにかかった時間(`warm_up`)。
    pub connect_ms: Option<f64>,
    /// モデルが書いた `wait` の、頼んだ時間と実際に待った時間の合計。
    pub wait_requested_ms: Option<f64>,
    pub wait_actual_ms: Option<f64>,
    /// 画面が落ち着くのを自動で待った時間の合計。
    pub settle_ms: Option<f64>,
    /// 自動の一時停止(autonomy auto)の合計。中断した分も予定の長さで数える。
    pub auto_pause_ms: Option<f64>,
    /// 観測(キャプチャと要素の表)にかかった時間。ターンごとの、フレームを確認した時刻から
    /// リクエストを送る時刻までの合計([`observation_ms`]の説明を参照)。
    pub observation_ms: Option<f64>,
    /// プランナーのトークン数の合計(decider の分は含まない)。
    pub input_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
    pub cache_write_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    /// `max_tokens` で打ち切られた返信の数。
    pub max_tokens_cuts: Option<u32>,
}

fn kind(v: &Value) -> Option<&str> {
    v.get("type").and_then(Value::as_str)
}

fn f(v: &Value, key: &str) -> Option<f64> {
    v.get(key).and_then(Value::as_f64)
}

fn u(v: &Value, key: &str) -> Option<u64> {
    v.get(key).and_then(Value::as_u64)
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn sum(values: impl Iterator<Item = Option<f64>>) -> Option<f64> {
    values.fold(None, |acc, v| match (acc, v) {
        (a, None) => a,
        (None, Some(v)) => Some(v),
        (Some(a), Some(v)) => Some(a + v),
    })
}

fn sum_u(values: impl Iterator<Item = Option<u64>>) -> Option<u64> {
    values.fold(None, |acc, v| match (acc, v) {
        (a, None) => a,
        (None, Some(v)) => Some(v),
        (Some(a), Some(v)) => Some(a.saturating_add(v)),
    })
}

fn u32_of(n: u64) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

impl RunStats {
    /// 1 回の実行のイベント(最初の `run_start` から)。実行が終わっていなければ、
    /// 合計時間などの終わりでしか決まらない値は `None`。
    pub fn from_events(run: &[Value]) -> Self {
        let of = |k: &'static str| run.iter().filter(move |e| kind(e) == Some(k));
        let done = of(kinds::RUN_DONE).next_back();
        let modern = done.is_some_and(|d| d.get("done_check_ms").is_some());
        let zero = |v: Option<f64>| v.or(modern.then_some(0.0));
        let start_t = of(kinds::RUN_START).next().and_then(|e| f(e, "t"));
        let total_ms = done
            .and_then(|d| f(d, "t"))
            .zip(start_t)
            .map(|(end, start)| round1((end - start) * 1000.0));

        let ttfts: Vec<f64> = of(kinds::TURN_DONE)
            .filter_map(|e| f(e, "ttft_ms"))
            .collect();
        let ttft_sum = (!ttfts.is_empty()).then(|| ttfts.iter().sum::<f64>());
        let ttft_avg = ttft_sum.map(|s| s / ttfts.len() as f64);

        let decider = sum(of(kinds::DECISION).map(|e| {
            e.get("answers")
                .and_then(Value::as_array)
                .and_then(|a| a.iter().filter_map(|x| f(x, "latency_ms")).reduce(f64::max))
        }));
        let done_check = sum(of(kinds::DONE_CHECK_TIMING).map(|e| f(e, "latency_ms")))
            .or_else(|| done.and_then(|d| f(d, "done_check_ms")));

        let usage = |key: &'static str| {
            sum_u(of(kinds::TURN_DONE).map(move |e| e.get("usage").and_then(|x| u(x, key))))
        };

        let mut cut_turns: Vec<u64> = of(kinds::TRUNCATED).filter_map(|e| u(e, "turn")).collect();
        cut_turns.extend(of(kinds::TURN_DONE).filter_map(|e| {
            let max = e
                .get("usage")
                .and_then(|x| x.get("stop_reason"))
                .and_then(Value::as_str)
                == Some("max_tokens");
            u(e, "turn").filter(|_| max)
        }));
        cut_turns.sort_unstable();
        cut_turns.dedup();
        let planner_ran = of(kinds::TURN_DONE).next().is_some();

        let observation = observation_ms(run);

        Self {
            total_ms,
            turns: done.and_then(|d| u(d, "turns")).map(u32_of),
            commands: done.and_then(|d| u(d, "commands")).map(u32_of),
            ttft_sum_ms: ttft_sum.map(round1),
            ttft_avg_ms: ttft_avg.map(round1),
            decider_ms: zero(decider).map(round1),
            done_check_ms: zero(done_check).map(round1),
            connect_ms: sum(of(kinds::WARM_UP).map(|e| f(e, "connect_ms"))).map(round1),
            wait_requested_ms: zero(sum(of(kinds::COMMAND).map(|e| f(e, "wait_requested_ms"))))
                .map(round1),
            wait_actual_ms: zero(sum(of(kinds::COMMAND).map(|e| f(e, "wait_actual_ms"))))
                .map(round1),
            settle_ms: zero(sum(of(kinds::COMMAND).map(|e| f(e, "settle_ms")))).map(round1),
            auto_pause_ms: Some(round1(
                sum(of(kinds::AUTO_PAUSE).map(|e| f(e, "seconds").map(|s| s * 1000.0)))
                    .unwrap_or(0.0),
            )),
            observation_ms: observation.map(round1),
            input_tokens: usage("input_tokens"),
            cache_read_tokens: usage("cache_read_input_tokens"),
            cache_write_tokens: usage("cache_creation_input_tokens"),
            output_tokens: usage("output_tokens"),
            max_tokens_cuts: planner_ran.then(|| u32_of(cut_turns.len() as u64)),
        }
    }

    /// `run_summary` の本体。知らない値は `null`。
    pub fn to_json(&self) -> Value {
        json!({
            "total_ms": self.total_ms,
            "turns": self.turns,
            "commands": self.commands,
            "ttft_sum_ms": self.ttft_sum_ms,
            "ttft_avg_ms": self.ttft_avg_ms,
            "decider_ms": self.decider_ms,
            "done_check_ms": self.done_check_ms,
            "connect_ms": self.connect_ms,
            "wait_requested_ms": self.wait_requested_ms,
            "wait_actual_ms": self.wait_actual_ms,
            "settle_ms": self.settle_ms,
            "auto_pause_ms": self.auto_pause_ms,
            "observation_ms": self.observation_ms,
            "input_tokens": self.input_tokens,
            "cache_read_tokens": self.cache_read_tokens,
            "cache_write_tokens": self.cache_write_tokens,
            "output_tokens": self.output_tokens,
            "max_tokens_cuts": self.max_tokens_cuts,
        })
    }

    /// [`to_json`](Self::to_json) が書いたものを読み戻す。
    pub fn from_json(v: &Value) -> Self {
        let n32 = |k: &str| u(v, k).map(u32_of);
        Self {
            total_ms: f(v, "total_ms"),
            turns: n32("turns"),
            commands: n32("commands"),
            ttft_sum_ms: f(v, "ttft_sum_ms"),
            ttft_avg_ms: f(v, "ttft_avg_ms"),
            decider_ms: f(v, "decider_ms"),
            done_check_ms: f(v, "done_check_ms"),
            connect_ms: f(v, "connect_ms"),
            wait_requested_ms: f(v, "wait_requested_ms"),
            wait_actual_ms: f(v, "wait_actual_ms"),
            settle_ms: f(v, "settle_ms"),
            auto_pause_ms: f(v, "auto_pause_ms"),
            observation_ms: f(v, "observation_ms"),
            input_tokens: u(v, "input_tokens"),
            cache_read_tokens: u(v, "cache_read_tokens"),
            cache_write_tokens: u(v, "cache_write_tokens"),
            output_tokens: u(v, "output_tokens"),
            max_tokens_cuts: n32("max_tokens_cuts"),
        }
    }
}

/// ターンごとの観測の時間の合計。ターンの `observation_ms`(新しいログ)、なければその
/// ターンの最初の `timing` の `clocks.observation`、なければ最初の `command` の
/// `clocks` 行の `obs=`(古いログ)を使う。`request_t - frame_t` は使わない。フレームが
/// リングで待った時間や割り込みのあとの待ちを含み、観測の時間より何倍も長くなるためである。
fn observation_ms(run: &[Value]) -> Option<f64> {
    let mut turns: std::collections::BTreeMap<u64, Option<f64>> = std::collections::BTreeMap::new();
    let mut from_timing: std::collections::BTreeMap<u64, f64> = std::collections::BTreeMap::new();
    let mut from_command: std::collections::BTreeMap<u64, f64> = std::collections::BTreeMap::new();
    for e in run {
        match kind(e) {
            Some(kinds::TURN) => {
                if let Some(n) = u(e, "turn") {
                    turns.insert(n, f(e, "observation_ms"));
                }
            }
            Some(kinds::TIMING) => {
                let obs = e
                    .get("clocks")
                    .and_then(|c| c.get("observation"))
                    .and_then(Value::as_f64);
                if let (Some(n), Some(v)) = (u(e, "turn"), obs) {
                    from_timing.entry(n).or_insert(v);
                }
            }
            Some(kinds::COMMAND) => {
                let obs = e
                    .get("clocks")
                    .and_then(Value::as_str)
                    .and_then(|c| c.split_whitespace().find_map(|w| w.strip_prefix("obs=")))
                    .and_then(|v| v.parse::<f64>().ok());
                if let (Some(n), Some(v)) = (u(e, "turn"), obs) {
                    from_command.entry(n).or_insert(v);
                }
            }
            _ => {}
        }
    }
    let mut ids: Vec<u64> = turns.keys().copied().collect();
    ids.extend(from_timing.keys().chain(from_command.keys()));
    ids.sort_unstable();
    ids.dedup();
    sum(ids.into_iter().map(|n| {
        turns
            .get(&n)
            .copied()
            .flatten()
            .or_else(|| from_timing.get(&n).copied())
            .or_else(|| from_command.get(&n).copied())
    }))
}

/// 実行中にためておく、数字だけのイベント。画面の文字、入力した文字、コマンドの行は
/// 持たない。`summary` の計算に要る項目だけを写す。
pub(crate) fn lean_event(kind: &str, fields: &Value, t: f64) -> Option<Value> {
    let keep: &[&str] = match kind {
        kinds::RUN_START => &[],
        kinds::RUN_DONE => &["turns", "commands", "done_check_ms"],
        kinds::TURN => &["turn", "frame_t", "request_t", "observation_ms"],
        kinds::TURN_DONE => &["turn", "ttft_ms"],
        kinds::WARM_UP => &["connect_ms"],
        kinds::COMMAND => &["wait_requested_ms", "wait_actual_ms", "settle_ms"],
        kinds::AUTO_PAUSE => &["seconds"],
        kinds::DONE_CHECK_TIMING => &["latency_ms"],
        kinds::TRUNCATED => &["turn"],
        kinds::DECISION => &[],
        _ => return None,
    };
    let mut out = serde_json::Map::new();
    out.insert("type".to_owned(), json!(kind));
    out.insert("t".to_owned(), json!(t));
    for k in keep {
        if let Some(v) = fields.get(*k) {
            out.insert((*k).to_owned(), v.clone());
        }
    }
    if kind == kinds::TURN_DONE {
        let usage = fields.get("usage");
        let pick = |k: &str| usage.and_then(|x| x.get(k)).cloned().unwrap_or(Value::Null);
        out.insert(
            "usage".to_owned(),
            json!({
                "input_tokens": pick("input_tokens"),
                "output_tokens": pick("output_tokens"),
                "cache_read_input_tokens": pick("cache_read_input_tokens"),
                "cache_creation_input_tokens": pick("cache_creation_input_tokens"),
                "stop_reason": pick("stop_reason"),
            }),
        );
    }
    if kind == kinds::DECISION {
        let latencies: Vec<Value> = fields
            .get("answers")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .map(|x| json!({ "latency_ms": x.get("latency_ms").cloned().unwrap_or(Value::Null) }))
                    .collect()
            })
            .unwrap_or_default();
        out.insert("answers".to_owned(), Value::Array(latencies));
    }
    Some(Value::Object(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(kind: &str, t: f64, rest: Value) -> Value {
        let mut v = rest;
        v["type"] = json!(kind);
        v["t"] = json!(t);
        v
    }

    fn new_run() -> Vec<Value> {
        let usage = |i, r, w| {
            json!({"input_tokens": i, "output_tokens": 10, "cache_read_input_tokens": r,
                   "cache_creation_input_tokens": w, "stop_reason": "end_turn"})
        };
        vec![
            ev("run_start", 1.0, json!({"task": "x"})),
            ev("warm_up", 1.05, json!({"connect_ms": 42.0})),
            ev(
                "turn",
                1.2,
                json!({"turn": 1, "frame_t": 1.1, "request_t": 1.2, "observation_ms": 100.0}),
            ),
            ev(
                "turn_done",
                2.0,
                json!({"turn": 1, "ttft_ms": 400.0, "usage": usage(100, 0, 900)}),
            ),
            ev("auto_pause", 2.1, json!({"seconds": 3.0})),
            ev(
                "command",
                2.5,
                json!({"wait_requested_ms": 1000.0, "wait_actual_ms": 300.0}),
            ),
            ev("command", 2.6, json!({"settle_ms": 120.0})),
            ev(
                "turn",
                3.0,
                json!({"turn": 2, "frame_t": 2.0, "request_t": 3.0, "observation_ms": 100.0}),
            ),
            ev(
                "turn_done",
                3.5,
                json!({"turn": 2, "ttft_ms": 200.0,
                       "usage": {"input_tokens": 50, "output_tokens": 5,
                                 "cache_read_input_tokens": 1000, "cache_creation_input_tokens": 0,
                                 "stop_reason": "max_tokens"}}),
            ),
            ev("truncated", 3.5, json!({"turn": 2, "tail": "x"})),
            ev(
                "decision",
                3.6,
                json!({"answers": [{"latency_ms": 300.0}, {"latency_ms": 500.0}]}),
            ),
            ev("done_check_timing", 3.7, json!({"latency_ms": 450.0})),
            ev(
                "run_done",
                5.0,
                json!({"turns": 2, "commands": 2, "done_check_ms": 450.0}),
            ),
        ]
    }

    #[test]
    fn sums_a_new_format_run_into_every_field() {
        let s = RunStats::from_events(&new_run());
        assert_eq!(s.total_ms, Some(4000.0));
        assert_eq!((s.turns, s.commands), (Some(2), Some(2)));
        assert_eq!((s.ttft_sum_ms, s.ttft_avg_ms), (Some(600.0), Some(300.0)));
        assert_eq!(s.decider_ms, Some(500.0));
        assert_eq!(s.done_check_ms, Some(450.0));
        assert_eq!(s.connect_ms, Some(42.0));
        assert_eq!(
            (s.wait_requested_ms, s.wait_actual_ms),
            (Some(1000.0), Some(300.0))
        );
        assert_eq!((s.settle_ms, s.auto_pause_ms), (Some(120.0), Some(3000.0)));
        assert_eq!(s.observation_ms, Some(200.0));
        assert_eq!((s.input_tokens, s.output_tokens), (Some(150), Some(15)));
        assert_eq!(
            (s.cache_read_tokens, s.cache_write_tokens),
            (Some(1000), Some(900))
        );
        assert_eq!(s.max_tokens_cuts, Some(1));
    }

    #[test]
    fn json_round_trips_and_keeps_unknowns_null() {
        let s = RunStats::from_events(&new_run());
        assert_eq!(RunStats::from_json(&s.to_json()), s);
        let empty = RunStats::from_events(&[ev("run_start", 0.0, json!({}))]).to_json();
        assert!(empty["total_ms"].is_null() && empty["input_tokens"].is_null());
        assert!(empty["connect_ms"].is_null() && empty["max_tokens_cuts"].is_null());
    }

    #[test]
    fn an_old_format_run_gets_what_its_records_allow_and_leaves_the_rest_blank() {
        let run = vec![
            ev("run_start", 0.0, json!({"task": "x"})),
            ev(
                "turn",
                0.2,
                json!({"turn": 1, "frame_t": 0.1, "request_t": 0.2}),
            ),
            ev("turn_done", 1.0, json!({"turn": 1, "ttft_ms": 800.0})),
            ev("auto_pause", 1.1, json!({"seconds": 3.0})),
            ev(
                "command",
                4.5,
                json!({"turn": 1, "index": 1, "clocks": "obs=100 ttft=800 line=5 disp=3 app=- total=910 ms"}),
            ),
            ev("run_done", 6.0, json!({"turns": 1, "commands": 1})),
        ];
        let s = RunStats::from_events(&run);
        assert_eq!(s.total_ms, Some(6000.0));
        assert_eq!(s.ttft_avg_ms, Some(800.0));
        assert_eq!(s.auto_pause_ms, Some(3000.0));
        assert_eq!(s.observation_ms, Some(100.0));
        assert_eq!(s.max_tokens_cuts, Some(0));
        for blank in [
            s.connect_ms,
            s.wait_requested_ms,
            s.wait_actual_ms,
            s.settle_ms,
            s.done_check_ms,
            s.decider_ms,
        ] {
            assert_eq!(blank, None);
        }
        assert_eq!((s.input_tokens, s.cache_read_tokens), (None, None));
    }

    #[test]
    fn a_run_that_never_finished_has_no_total() {
        let s = RunStats::from_events(&new_run()[..4]);
        assert_eq!((s.total_ms, s.turns), (None, None));
        assert_eq!(s.ttft_sum_ms, Some(400.0));
    }

    #[test]
    fn lean_events_keep_numbers_and_drop_text() {
        let turn_done = json!({"turn": 1, "text": "SECRET screen text", "prose": "SECRET",
            "ttft_ms": 10.0, "usage": {"input_tokens": 1, "stop_reason": "end_turn", "headers_ms": 3.0}});
        let lean = lean_event(kinds::TURN_DONE, &turn_done, 1.0).expect("kept");
        assert!(!lean.to_string().contains("SECRET"));
        let command = json!({"line": "type \"SECRET\"", "written": "SECRET", "settle_ms": 5.0});
        let lean = lean_event(kinds::COMMAND, &command, 1.0).expect("kept");
        assert!(!lean.to_string().contains("SECRET"));
        assert_eq!(lean["settle_ms"], 5.0);
        assert!(lean_event(kinds::LINE, &json!({"line": "SECRET"}), 1.0).is_none());
    }

    #[test]
    fn observation_ignores_how_long_a_frame_waited_before_the_request() {
        let turn = |n: u64, frame_t: f64, request_t: f64| {
            ev(
                "turn",
                request_t,
                json!({"turn": n, "frame_t": frame_t, "request_t": request_t}),
            )
        };
        let command = |n: u64, i: u64, obs: &str| {
            ev(
                "command",
                0.0,
                json!({"turn": n, "index": i,
                       "clocks": format!("obs={obs} ttft=1700 line=40 disp=16 app=- total=2760 ms")}),
            )
        };
        let run = vec![
            ev("run_start", 0.0, json!({})),
            turn(1, 589.0, 591.1),
            command(1, 1, "1030"),
            command(1, 2, "1030"),
            turn(2, 590.0, 597.0),
            command(2, 1, "80"),
            command(2, 2, "80"),
            turn(3, 591.0, 600.0),
            command(3, 1, "-"),
            turn(4, 592.0, 606.0),
            ev("run_done", 7.0, json!({"turns": 4, "commands": 5})),
        ];
        let s = RunStats::from_events(&run);
        assert_eq!(s.observation_ms, Some(1110.0));
    }

    #[test]
    fn a_turn_prefers_its_own_observation_then_timing_then_the_command_line() {
        let run = vec![
            ev("turn", 1.0, json!({"turn": 1, "observation_ms": 70.0})),
            ev(
                "command",
                1.1,
                json!({"turn": 1, "index": 1, "clocks": "obs=999 ttft=1 line=1 disp=1 app=- total=1 ms"}),
            ),
            ev("turn", 2.0, json!({"turn": 2})),
            ev(
                "timing",
                2.1,
                json!({"turn": 2, "index": 1, "clocks": {"observation": 30.5}}),
            ),
            ev(
                "command",
                2.2,
                json!({"turn": 2, "index": 1, "clocks": "obs=888 ttft=1 line=1 disp=1 app=- total=1 ms"}),
            ),
            ev(
                "timing",
                2.3,
                json!({"turn": 2, "index": 2, "clocks": {"observation": 31.0}}),
            ),
        ];
        assert_eq!(RunStats::from_events(&run).observation_ms, Some(100.5));
    }

    #[test]
    fn a_run_without_any_observation_record_leaves_it_blank() {
        let run = vec![ev(
            "turn",
            1.0,
            json!({"turn": 1, "frame_t": 0.1, "request_t": 5.0}),
        )];
        assert_eq!(RunStats::from_events(&run).observation_ms, None);
    }
}
