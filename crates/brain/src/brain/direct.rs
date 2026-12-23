//! モデルを呼ばずに実行するもの。即時コマンドと、計画より先に開くアプリ。

use bytes::Bytes;
use vsa_types::{ElementTable, Frame};

use super::*;
use crate::util::element_name;

/// モデルなしの実行が行うこと。
pub(super) enum Batch {
    /// 呼び出し側が組み立てた（パース済みの）コマンド。バッチを手で
    /// 作るのはテストだけで、いまのところ、どのフロントエンドも必要としていない。
    #[cfg(test)]
    Commands(Vec<ParsedCommand>),
    /// 即時コマンド。実行のフレームに対して計画する。
    Intent(Intent),
    /// 名前で見つけた要素を押す、組み立て済みのコマンドと、見つけたフレームと表。
    Found(SharedFrame, Arc<ElementTable>, ParsedCommand),
}

impl Batch {
    /// 画面を見なくても組み立てられ、判定もできるか。アプリを開くだけなら、座標も要素も
    /// 使わず、ゲートも画面を見ない。
    fn needs_no_screen(&self) -> bool {
        matches!(self, Self::Intent(Intent::Open { .. }))
    }
}

/// 画面を撮る前に実行するコマンドの、ターンのフレームの代わり。
fn unseen(now: f64) -> SharedFrame {
    Arc::new(Frame {
        jpeg: Bytes::new(),
        width: 1,
        height: 1,
        t: now,
        seq: crate::dispatch::UNSEEN_SEQ,
        display: None,
        changed: false,
        diff: 0.0,
        changed_rect: None,
        changed_in_focus: false,
        label: String::new(),
    })
}

impl Brain {
    /// 即時コマンドと明示的なコマンド一覧。1 つのフレームに対して、順に
    /// gate を通して実行する。モデルの呼び出しも検証もない。
    pub(super) async fn run_batch(&mut self, label: &str, batch: Batch) -> RunResult {
        let sh = Arc::clone(&self.sh);
        let Self {
            sink,
            tasks,
            last_scroll,
            ..
        } = self;
        let mut sink = SinkGuard::new(sink.as_mut(), sh.release_report());
        sh.interrupt.clear();
        let mut run = Run::new(label, false);
        run.follow_up = follow_up_of(&std::mem::take(&mut self.earlier));
        let mut result = RunResult::new(RunStatus::Done);
        let lines: Option<Vec<&str>> = match &batch {
            #[cfg(test)]
            Batch::Commands(c) => Some(c.iter().map(|c| c.line.as_str()).collect()),
            Batch::Intent(_) | Batch::Found(..) => None,
        };
        log_start(&sh, label, Some(lines.unwrap_or_default()));
        let blind = batch.needs_no_screen();
        let found = match &batch {
            Batch::Found(frame, ..) => Some(Arc::clone(frame)),
            _ => None,
        };
        if let Some(t) = self.after_input.filter(|_| !blind && found.is_none()) {
            // 直前の入力の結果が写る前の画面で、コマンドを組み立てない。
            let _ = unless_stopped(&sh, settle_after_input(&sh, t)).await;
        }
        let frame = match found.or_else(|| sh.feed.newest()) {
            Some(f) => Some(f),
            None if blind => Some(unseen(sh.clock.now())),
            None => unless_stopped(&sh, sh.feed.wait_first(sh.cfg.first_frame_timeout))
                .await
                .flatten(),
        };
        let prepared = match frame {
            None => Err(match batch {
                Batch::Intent(_) | Batch::Found(..) => InstantError::NoFrame.to_string(),
                #[cfg(test)]
                Batch::Commands(_) => NO_FRAMES.to_owned(),
            }),
            Some(frame) => match stale_screen(&sh).filter(|_| !blind) {
                Some(why) => Err(why),
                None => prepare(&sh, frame, batch).await,
            },
        };
        let (frame, table, commands) = match prepared {
            Ok(p) => p,
            Err(e) => {
                result.fail(RunStatus::Error, e);
                sink.release();
                stopped_wins(&sh, &mut result);
                return finish(&sh, run, result, 0);
            }
        };
        result.commands = u32::try_from(commands.len()).unwrap_or(u32::MAX);
        let now = sh.clock.now();
        let frame_t = frame.t.min(now);
        let mut turn = Turn::new(0, Arc::clone(&frame), table);
        {
            let abort = crate::util::Abort::default();
            let mut dispatcher =
                Dispatcher::new(&sh, sink.sink(), tasks, &mut run, &mut turn, &abort);
            for (i, cmd) in commands.into_iter().enumerate() {
                let index = u32::try_from(i + 1).unwrap_or(u32::MAX);
                let timing = ActionTiming {
                    frame_t,
                    mutating: cmd.command.is_mutating(),
                    ..ActionTiming::at(0, index, cmd.as_written(), now)
                };
                // ディスパッチャが順に評価する。その前の行を
                // コンテキストにする。
                dispatcher
                    .dispatch(Queued {
                        cmd,
                        timing,
                        assess: None,
                    })
                    .await;
            }
        }
        let problem = run.timings.iter().find_map(|t| {
            if t.verdict == Some(Verdict::Deny) {
                Some(format!("{}: denied", t.command))
            } else {
                t.error.as_ref().map(|e| format!("{}: {e}", t.command))
            }
        });
        if let Some(line) = run.declined.take() {
            // 取り消せない操作を、利用者が許可しなかった。
            result.set(RunStatus::Stopped, declined_summary(&line));
        } else if run.superseded {
            // 次の指示が来て、始めなかったコマンドがある。済んだとは言えない。
            result.set(RunStatus::Stopped, SUPERSEDED);
            result.error = None;
        } else if let Some(problem) = problem {
            result.fail(RunStatus::Error, problem);
        } else if sh.interrupt.is_set() {
            result.fail(RunStatus::Error, "interrupted");
        } else {
            result.set(RunStatus::Done, label);
        }
        sink.release();
        stopped_wins(&sh, &mut result);
        remember_scroll(last_scroll, &run, true);
        if run.last_dispatch_t.is_some() {
            self.after_input = run.last_dispatch_t;
        }
        finish(&sh, run, result, 0)
    }
}

/// 押して何かを起こす要素のロール。入力欄は、クリックのあとに何をしたいのかがわからないので
/// 入れない。
const PRESSABLE: &[&str] = &[
    "AXButton",
    "AXCheckBox",
    "AXLink",
    "AXMenuButton",
    "AXMenuItem",
    "AXPopUpButton",
    "AXRadioButton",
];

/// 大文字と小文字、空白、末尾の「…」の違いを除いた名前。
fn plain_name(name: &str) -> String {
    name.trim()
        .trim_end_matches(['…', '.'])
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect()
}

/// `names` を先頭から順に探し、その名前の押せる要素が1つだけあれば返す。無効な要素も数える。
/// 2つ以上あるか、表にアプリの要素が載りきっていなければ、どれのことか決められない。
fn only_named<'a>(table: &'a ElementTable, names: &[String]) -> Option<&'a vsa_types::Element> {
    if table.truncated {
        return None;
    }
    for name in names {
        let want = plain_name(name);
        if want.is_empty() {
            continue;
        }
        let mut hits = table.elements.iter().filter(|e| {
            PRESSABLE.contains(&e.role.as_str())
                && element_name(e).is_some_and(|n| plain_name(n) == want)
        });
        if let Some(hit) = hits.next() {
            return (hits.next().is_none() && hit.enabled).then_some(hit);
        }
    }
    None
}

impl Brain {
    /// 「保存をクリックして」の「保存」が、いまの画面に1つだけあれば、モデルを呼ばずに押す。
    /// 判定と確認は、モデルが書いたコマンドと同じゲートを通す。見つからないか迷うときは、
    /// 何もせずに `None`(モデルに任せる)。
    pub(super) async fn press_named(&mut self, text: &str) -> Option<RunResult> {
        let names = instant::named_press(text);
        let sh = Arc::clone(&self.sh);
        if names.is_empty() || sh.cfg.mode != Mode::Drive || sh.elements.is_none() {
            return None;
        }
        if let Some(t) = self.after_input {
            unless_stopped(&sh, settle_after_input(&sh, t)).await?;
        }
        let frame = unless_stopped(&sh, sh.feed.wait_first(sh.cfg.first_frame_timeout))
            .await
            .flatten()?;
        if stale_screen(&sh).is_some() {
            return None;
        }
        let table = read_table(&sh, &frame).await?;
        let id = only_named(&table, &names)?.id;
        let cmd = ParsedCommand::canonical(Command::PressElement { id }, 0);
        Some(self.run_batch(text, Batch::Found(frame, table, cmd)).await)
    }
}

/// フレームと、その要素テーブル、そのフレームで実行するコマンド。intent は
/// ユーザーのポインタの位置で計画する。すべてのコマンドは、このフレームに対して
/// もう一度検査する。`Err` はユーザー向けのメッセージ。
async fn prepare(
    sh: &Shared,
    frame: SharedFrame,
    batch: Batch,
) -> Result<
    (
        SharedFrame,
        Option<Arc<vsa_types::ElementTable>>,
        Vec<ParsedCommand>,
    ),
    String,
> {
    let blind = batch.needs_no_screen();
    let mut read = None;
    let commands = match batch {
        #[cfg(test)]
        Batch::Commands(c) => c,
        Batch::Found(_, table, cmd) => {
            read = Some(table);
            vec![cmd]
        }
        Batch::Intent(intent) => {
            let pointer = sh
                .cursor
                .as_ref()
                .filter(|_| frame.display.is_some())
                .and_then(|f| f())
                .and_then(|g| Mapping::for_frame(&frame).to_shot(g));
            instant::plan(&intent, frame.width, frame.height, pointer).map_err(|e| e.to_string())?
        }
    };
    if commands.is_empty() {
        return Err("no command lines".to_owned());
    }
    let limit = usize::try_from(sh.cfg.max_commands_per_turn).unwrap_or(usize::MAX);
    if commands.len() > limit {
        return Err(format!(
            "{} commands: at most {limit} run at once",
            commands.len()
        ));
    }
    let table = if read.is_some() {
        read
    } else if blind {
        None
    } else {
        read_table(sh, &frame).await
    };
    let cfg = ParserConfig {
        elements: table.clone(),
        ..ParserConfig::pixels(frame.width, frame.height)
    };
    let mut checked = Vec::with_capacity(commands.len());
    for (i, cmd) in commands.into_iter().enumerate() {
        match parse_line(&cmd.line, i, &cfg) {
            Some(Parsed::Command(c)) if c.command == cmd.command => checked.push(cmd),
            Some(Parsed::Rejected(r)) => return Err(format!("{:?}: {}", r.raw, r.reason)),
            _ => return Err(format!("{:?} is not a command", cmd.line)),
        }
    }
    Ok((frame, table, checked))
}

/// 「Chromeを開いて、…」のように、最初に開くアプリかフォルダがはっきりしている指示では、
/// 計画を待たずに先に開く。モデルの最初の返答は、開いたあとの画面を見て書けるので、
/// `open` だけの1ターンが減る。開いた結果は、ふつうの行と同じようにコンテキストに残る。
/// すでに最前面なら何もしない。返すのは、実行に回したコマンドの数。
pub(super) async fn head_start(
    sh: &Shared,
    sink: &mut dyn CommandSink,
    tasks: &mut TaskStore,
    run: &mut Run,
    task: &str,
) -> u32 {
    let Some(name) = instant::head_open(task) else {
        return 0;
    };
    // Background では前面に出ないので、画面の変化を待つだけになる。
    if sh.cfg.mode != Mode::Drive
        || sh.stop.is_stopped()
        || sh.wrap_up.is_set()
        || stale_screen(sh).is_some()
    {
        return 0;
    }
    let front = sh.frontmost_app.as_ref().and_then(|f| f());
    if front.is_some_and(|f| crate::util::same_app(name, &f)) {
        return 0;
    }
    let Some(frame) = sh.feed.newest() else {
        return 0;
    };
    let now = sh.clock.now();
    let cmd = ParsedCommand::canonical(
        Command::Open {
            name: name.to_owned(),
        },
        0,
    );
    let timing = ActionTiming {
        frame_t: frame.t.min(now),
        mutating: cmd.command.is_mutating(),
        ..ActionTiming::at(0, 1, cmd.as_written(), now)
    };
    let mut turn = Turn::new(0, frame, None);
    let abort = crate::util::Abort::default();
    Dispatcher::new(sh, sink, tasks, run, &mut turn, &abort)
        .dispatch(Queued {
            cmd,
            timing,
            assess: None,
        })
        .await;
    1
}
