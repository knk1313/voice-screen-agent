//! `vsa replay` の、実行ごとの時間の内訳の表と JSON。
//! 1 行が 1 回の実行で、最後に合計と平均の行を足す。計算は `vsa_brain::RunStats`。

use serde_json::{Value, json};
use vsa_brain::{RunStats, RunStatus, fit_columns};
use vsa_types::text::display_width;

/// 表の 1 行になる、読み戻した実行。
#[derive(Clone, Debug, PartialEq)]
pub struct RunRow {
    pub log: String,
    pub task: String,
    pub status: Option<RunStatus>,
    /// ログに `run_summary` があった(なければイベントから計算した)。
    pub recorded: bool,
    pub stats: RunStats,
}

#[derive(Clone, Copy)]
enum Cell {
    Secs,
    Count,
    Tokens,
}

struct Col {
    head: &'static str,
    cell: Cell,
    get: fn(&RunStats) -> Option<f64>,
}

type Getter = fn(&RunStats) -> Option<f64>;
type Reduce = fn(&[&RunStats], Getter) -> Option<f64>;

const COLS: [Col; 16] = [
    Col {
        head: "total",
        cell: Cell::Secs,
        get: |s| s.total_ms,
    },
    Col {
        head: "turns",
        cell: Cell::Count,
        get: |s| s.turns.map(f64::from),
    },
    Col {
        head: "cmds",
        cell: Cell::Count,
        get: |s| s.commands.map(f64::from),
    },
    Col {
        head: "ttft",
        cell: Cell::Secs,
        get: |s| s.ttft_sum_ms,
    },
    Col {
        head: "tt/t",
        cell: Cell::Secs,
        get: |s| s.ttft_avg_ms,
    },
    Col {
        head: "dec",
        cell: Cell::Secs,
        get: |s| s.decider_ms,
    },
    Col {
        head: "chk",
        cell: Cell::Secs,
        get: |s| s.done_check_ms,
    },
    Col {
        head: "conn",
        cell: Cell::Secs,
        get: |s| s.connect_ms,
    },
    Col {
        head: "settl",
        cell: Cell::Secs,
        get: |s| s.settle_ms,
    },
    Col {
        head: "pause",
        cell: Cell::Secs,
        get: |s| s.auto_pause_ms,
    },
    Col {
        head: "obs",
        cell: Cell::Secs,
        get: |s| s.observation_ms,
    },
    Col {
        head: "in",
        cell: Cell::Tokens,
        get: |s| s.input_tokens.map(|n| n as f64),
    },
    Col {
        head: "cr",
        cell: Cell::Tokens,
        get: |s| s.cache_read_tokens.map(|n| n as f64),
    },
    Col {
        head: "cw",
        cell: Cell::Tokens,
        get: |s| s.cache_write_tokens.map(|n| n as f64),
    },
    Col {
        head: "out",
        cell: Cell::Tokens,
        get: |s| s.output_tokens.map(|n| n as f64),
    },
    Col {
        head: "cut",
        cell: Cell::Count,
        get: |s| s.max_tokens_cuts.map(f64::from),
    },
];

/// `wait` 列は、頼んだ時間と実際に待った時間を 1 つのセルに並べる。
const WAIT_WIDTH: usize = 9;
const COL_WIDTH: usize = 6;
const TASK_WIDTH: usize = 14;
const STATUS_WIDTH: usize = 10;

fn cell(value: Option<f64>, kind: Cell, avg: bool) -> String {
    let Some(v) = value else {
        return "-".to_owned();
    };
    match kind {
        Cell::Secs => format!("{:.1}", v / 1000.0),
        Cell::Count if avg => format!("{v:.1}"),
        Cell::Count => format!("{v:.0}"),
        Cell::Tokens if v >= 1000.0 => format!("{:.1}k", v / 1000.0),
        Cell::Tokens => format!("{v:.0}"),
    }
}

fn wait_cell(requested: Option<f64>, actual: Option<f64>) -> String {
    format!(
        "{}/{}",
        cell(requested, Cell::Secs, false),
        cell(actual, Cell::Secs, false)
    )
}

fn pad_left(text: &str, width: usize) -> String {
    format!(
        "{}{text}",
        " ".repeat(width.saturating_sub(display_width(text)))
    )
}

fn row_line(label: &str, task: &str, status: &str, cells: &[String], wait: &str) -> String {
    let mut line = format!(
        "{}  {}  {}",
        pad_left(label, 3),
        fit_columns(task, TASK_WIDTH),
        fit_columns(status, STATUS_WIDTH)
    );
    for (i, c) in cells.iter().enumerate() {
        line.push_str(&pad_left(c, COL_WIDTH));
        if i == 7 {
            line.push_str(&pad_left(wait, WAIT_WIDTH));
        }
    }
    line
}

fn column_sum(rows: &[&RunStats], get: fn(&RunStats) -> Option<f64>) -> Option<f64> {
    rows.iter()
        .filter_map(|s| get(s))
        .fold(None, |a, v| Some(a.unwrap_or(0.0) + v))
}

fn column_mean(rows: &[&RunStats], get: fn(&RunStats) -> Option<f64>) -> Option<f64> {
    let known: Vec<f64> = rows.iter().filter_map(|s| get(s)).collect();
    (!known.is_empty()).then(|| known.iter().sum::<f64>() / known.len() as f64)
}

/// 実行ごとの表。単位は秒(トークンは個、1000 以上は k)。知らない値は `-`。
pub fn breakdown_table(rows: &[RunRow]) -> String {
    let head_cells: Vec<String> = COLS.iter().map(|c| c.head.to_owned()).collect();
    let head = row_line("#", "task", "result", &head_cells, "wait r/a");
    let mut out = vec![head.clone(), "-".repeat(display_width(&head))];
    for (i, r) in rows.iter().enumerate() {
        let cells: Vec<String> = COLS
            .iter()
            .map(|c| cell((c.get)(&r.stats), c.cell, false))
            .collect();
        let status = r
            .status
            .map_or_else(|| "unfinished".to_owned(), |s| s.name().to_owned());
        let wait = wait_cell(r.stats.wait_requested_ms, r.stats.wait_actual_ms);
        out.push(row_line(
            &(i + 1).to_string(),
            &r.task,
            &status,
            &cells,
            &wait,
        ));
    }
    if !rows.is_empty() {
        let all: Vec<&RunStats> = rows.iter().map(|r| &r.stats).collect();
        out.push("-".repeat(display_width(&out[0])));
        let sums: Vec<String> = COLS
            .iter()
            .map(|c| {
                if c.head == "tt/t" {
                    "-".to_owned()
                } else {
                    cell(column_sum(&all, c.get), c.cell, false)
                }
            })
            .collect();
        let sum_wait = wait_cell(
            column_sum(&all, |s| s.wait_requested_ms),
            column_sum(&all, |s| s.wait_actual_ms),
        );
        out.push(row_line("", "sum", "", &sums, &sum_wait));
        let means: Vec<String> = COLS
            .iter()
            .map(|c| cell(column_mean(&all, c.get), c.cell, true))
            .collect();
        let mean_wait = wait_cell(
            column_mean(&all, |s| s.wait_requested_ms),
            column_mean(&all, |s| s.wait_actual_ms),
        );
        out.push(row_line("", "average", "", &means, &mean_wait));
    }
    out.join("\n")
}

fn totals_json(rows: &[RunRow], f: Reduce) -> Value {
    let all: Vec<&RunStats> = rows.iter().map(|r| &r.stats).collect();
    json!({
        "total_ms": f(&all, |s| s.total_ms),
        "turns": f(&all, |s| s.turns.map(f64::from)),
        "commands": f(&all, |s| s.commands.map(f64::from)),
        "ttft_sum_ms": f(&all, |s| s.ttft_sum_ms),
        "ttft_avg_ms": f(&all, |s| s.ttft_avg_ms),
        "decider_ms": f(&all, |s| s.decider_ms),
        "done_check_ms": f(&all, |s| s.done_check_ms),
        "connect_ms": f(&all, |s| s.connect_ms),
        "wait_requested_ms": f(&all, |s| s.wait_requested_ms),
        "wait_actual_ms": f(&all, |s| s.wait_actual_ms),
        "settle_ms": f(&all, |s| s.settle_ms),
        "auto_pause_ms": f(&all, |s| s.auto_pause_ms),
        "observation_ms": f(&all, |s| s.observation_ms),
        "input_tokens": f(&all, |s| s.input_tokens.map(|n| n as f64)),
        "cache_read_tokens": f(&all, |s| s.cache_read_tokens.map(|n| n as f64)),
        "cache_write_tokens": f(&all, |s| s.cache_write_tokens.map(|n| n as f64)),
        "output_tokens": f(&all, |s| s.output_tokens.map(|n| n as f64)),
        "max_tokens_cuts": f(&all, |s| s.max_tokens_cuts.map(f64::from)),
    })
}

/// `--json` の出力。`runs`(実行ごと)、`totals`(合計)、`averages`(平均)。
/// 知らない値は `null`。`task` は利用者が頼んだ文なので、共有するときは注意する。
pub fn breakdown_json(rows: &[RunRow]) -> Value {
    let runs: Vec<Value> = rows
        .iter()
        .map(|r| {
            let mut v = r.stats.to_json();
            v["log"] = json!(r.log);
            v["task"] = json!(r.task);
            v["status"] = json!(r.status.map(RunStatus::name));
            v["recorded"] = json!(r.recorded);
            v
        })
        .collect();
    json!({
        "runs": runs,
        "totals": totals_json(rows, column_sum),
        "averages": totals_json(rows, column_mean),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(task: &str, stats: RunStats) -> RunRow {
        RunRow {
            log: "1-1.jsonl".into(),
            task: task.into(),
            status: Some(RunStatus::Done),
            recorded: true,
            stats,
        }
    }

    fn full() -> RunStats {
        RunStats {
            total_ms: Some(12_300.0),
            turns: Some(3),
            commands: Some(5),
            ttft_sum_ms: Some(4_000.0),
            ttft_avg_ms: Some(1_333.3),
            decider_ms: Some(500.0),
            done_check_ms: Some(900.0),
            connect_ms: Some(40.0),
            wait_requested_ms: Some(2_000.0),
            wait_actual_ms: Some(600.0),
            settle_ms: Some(300.0),
            auto_pause_ms: Some(0.0),
            observation_ms: Some(700.0),
            input_tokens: Some(150),
            cache_read_tokens: Some(2_400),
            cache_write_tokens: Some(900),
            output_tokens: Some(40),
            max_tokens_cuts: Some(0),
        }
    }

    #[test]
    fn rows_show_seconds_tokens_and_dashes_for_unknowns() {
        let old = RunStats {
            total_ms: Some(6_000.0),
            ..RunStats::default()
        };
        let table = breakdown_table(&[row("new", full()), row("old", old)]);
        let lines: Vec<&str> = table.lines().collect();
        assert!(
            lines[0].contains("cr") && lines[0].contains("wait r/a"),
            "{table}"
        );
        assert!(
            lines[2].contains("12.3") && lines[2].contains("2.0/0.6") && lines[2].contains("2.4k"),
            "{table}"
        );
        assert!(
            lines[3].contains("6.0") && lines[3].contains('-'),
            "{table}"
        );
        assert!(!lines[3].contains("2.4k"), "{table}");
    }

    #[test]
    fn totals_add_up_and_averages_skip_unknowns() {
        let old = RunStats {
            total_ms: Some(6_000.0),
            ..RunStats::default()
        };
        let table = breakdown_table(&[row("new", full()), row("old", old)]);
        let sum = table
            .lines()
            .find(|l| l.contains(" sum "))
            .expect("sum row");
        let avg = table
            .lines()
            .find(|l| l.contains("average"))
            .expect("average row");
        assert!(sum.contains("18.3"), "{sum}");
        assert!(avg.contains("9.2"), "{avg}");
        assert!(
            avg.contains("3.0"),
            "turns average over the one run that knows it: {avg}"
        );
        assert!(sum.contains("2.4k"), "{sum}");
    }

    #[test]
    fn every_line_has_the_same_display_width_with_cjk_tasks() {
        let long = "会議の予定を入れて、そのあとメールを書いて送信する".to_owned();
        let table = breakdown_table(&[
            row("short", full()),
            row(&long, full()),
            row("日本語", RunStats::default()),
        ]);
        let widths: Vec<usize> = table.lines().map(display_width).collect();
        assert!(
            widths.iter().all(|w| *w == widths[0]),
            "{table}\n{widths:?}"
        );
        assert!(table.contains("..."), "{table}");
    }

    #[test]
    fn no_runs_gives_only_the_header() {
        assert_eq!(breakdown_table(&[]).lines().count(), 2);
    }

    #[test]
    fn json_has_runs_totals_and_averages_with_nulls() {
        let old = RunStats::default();
        let v = breakdown_json(&[row("a", full()), row("b", old)]);
        assert_eq!(v["runs"].as_array().map(Vec::len), Some(2));
        assert_eq!(v["runs"][0]["task"], "a");
        assert_eq!(v["totals"]["total_ms"], 12_300.0);
        assert_eq!(v["averages"]["input_tokens"], 150.0);
        assert!(v["runs"][1]["total_ms"].is_null());
        assert!(breakdown_json(&[])["totals"]["total_ms"].is_null());
    }
}
