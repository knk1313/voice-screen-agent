//! 実行がどう終わったか。

use std::fmt;

use crate::timing::ActionTiming;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunStatus {
    /// タスクは完了した（検証済み、または検証する手段がなかった）。
    Done,
    /// モデルがユーザーに質問した（`say` だけ）。ユーザーは、新しい依頼で
    /// 答える。
    Asked,
    /// モデルは done と言ったが、decider は確認しなかった。
    Unverified,
    MaxTurns,
    Timeout,
    /// kill switch が作動した。
    Stopped,
    Error,
}

impl RunStatus {
    pub fn name(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Asked => "asked",
            Self::Unverified => "unverified",
            Self::MaxTurns => "max_turns",
            Self::Timeout => "timeout",
            Self::Stopped => "stopped",
            Self::Error => "error",
        }
    }

    /// [`RunStatus::name`] がこの名前を返すステータス。
    pub fn from_name(name: &str) -> Option<Self> {
        [
            Self::Done,
            Self::Asked,
            Self::Unverified,
            Self::MaxTurns,
            Self::Timeout,
            Self::Stopped,
            Self::Error,
        ]
        .into_iter()
        .find(|s| s.name() == name)
    }
}

impl fmt::Display for RunStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

#[derive(Clone, Debug)]
pub struct RunResult {
    pub status: RunStatus,
    pub summary: String,
    /// 実行したプランナーのターン（早期の done で放棄したターンは数えない）。
    pub turns: u32,
    /// モデルが書いたコマンド行（却下された行は数えない）。
    pub commands: u32,
    pub timings: Vec<ActionTiming>,
    pub error: Option<String>,
    /// 実行が検証されたときの、`step_done` の確率。
    pub verified_p: Option<f64>,
    /// `done` の確認（`step_done` を含む）にかかった時間の合計（ミリ秒）。確認しなかった
    /// 実行は `None`。プランナーのターンや待ちの時間は含まない。
    pub done_check_ms: Option<f64>,
    /// モデルが書いた `done` の要約。`done` の行を実行したときに入れ、止められても
    /// 消さない(止める前に作業が済んでいたことを、次の指示に伝えるため)。
    pub claimed_done: Option<String>,
    /// 最後に確定した行(結果つき、最大8行)。古い順。
    pub recent: Vec<String>,
}

impl RunResult {
    /// 開始できなかった（またはエラーで終わった）実行。理由を付ける。
    pub fn failed(error: impl Into<String>) -> Self {
        Self {
            error: Some(error.into()),
            ..Self::new(RunStatus::Error)
        }
    }

    pub(crate) fn new(status: RunStatus) -> Self {
        Self {
            status,
            summary: String::new(),
            turns: 0,
            commands: 0,
            timings: Vec::new(),
            error: None,
            verified_p: None,
            done_check_ms: None,
            claimed_done: None,
            recent: Vec::new(),
        }
    }

    pub(crate) fn set(&mut self, status: RunStatus, summary: impl Into<String>) {
        self.status = status;
        self.summary = summary.into();
    }

    pub(crate) fn fail(&mut self, status: RunStatus, error: impl Into<String>) {
        self.status = status;
        self.error = Some(error.into());
    }
}
