//! executor の契約。検証済みの 1 つのコマンドを実行し、何が起きたかを報告する。

use async_trait::async_trait;

use crate::command::ParsedCommand;
use crate::event::{HeldState, OsEvent};
use crate::frame::Frame;

/// コマンドがどのように作用したか。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Via {
    /// 計画と記録だけを行い、何も投稿していない。
    DryRun,
    /// システムのストリームへのイベント（実際のポインタとキーボード）。
    HidEvents,
    /// 1 つのプロセスに届けるイベント。
    PidEvents,
    /// アクセシビリティ: コントロールを押した。
    AxPress,
    /// アクセシビリティ: キーボードのフォーカスを移した。
    AxFocus,
    /// アクセシビリティ: フィールドにテキストを挿入した。
    AxInsert,
    /// 補助プロセス（`open`）。
    Subprocess,
    /// オーバーレイに表示した（guide モード）。
    Overlay,
    /// OS に対してやることがない（say、note、done など）。
    Noop,
}

impl Via {
    pub fn name(self) -> &'static str {
        match self {
            Self::DryRun => "dry-run",
            Self::HidEvents => "hid-events",
            Self::PidEvents => "pid-events",
            Self::AxPress => "ax-press",
            Self::AxFocus => "ax-focus",
            Self::AxInsert => "ax-insert",
            Self::Subprocess => "subprocess",
            Self::Overlay => "overlay",
            Self::Noop => "noop",
        }
    }
}

/// コマンドが実行されなかった（または最後まで終わらなかった）理由。`Display` の
/// テキストは、プランナーモデルへのフィードバックとしてそのまま返る。そのため
/// 短くし、何を変えるべきかを書く。
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum ExecError {
    /// コマンドの実行前または実行中に、kill switch が作動した。
    #[error("stopped")]
    Stopped,
    /// コマンドの実行中に、ユーザーが操作を取り戻した（または計画が古くなった）。
    #[error("interrupted")]
    Interrupted,
    /// コマンドが操作する対象の要素やアプリが、フレームに写っていたものと
    /// 変わっている。何が変わったかは detail に書く。
    #[error("stale_target: {0}")]
    StaleTarget(String),
    /// `#N` が、このターンの要素テーブルにない。
    #[error("unknown element #{0}")]
    UnknownElement(u32),
    /// 要素コマンドが届いたが、このターンにテーブルを読んでいない。
    #[error("no element table this turn")]
    NoElementTable,
    #[error("element is disabled")]
    ElementDisabled,
    /// ポインタのコマンドは、座標を変換するためにフレームが要る。
    #[error("no frame to map coordinates")]
    NoMapping,
    /// この executor は、この系統のコマンドを実行しない。ペイロードが
    /// その系統名（"guide"、"element"）を持つ。
    #[error("{0} commands need another executor")]
    WrongSink(&'static str),
    /// このプラットフォームでは実行できない（例: macOS でない）。
    #[error("unsupported on this system")]
    Unsupported,
    /// 上記以外のすべて。短い理由を付ける。
    #[error("{0}")]
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct ExecOutcome {
    /// コマンドが対応する OS イベント（live でなければ計画、live なら投稿したもの）。
    pub events: Vec<OsEvent>,
    /// 最後のイベントを投稿した（live でなければ計画した）セッション時刻。
    pub posted_t: Option<f64>,
    /// 実際に OS に届いたものがあれば true。
    pub injected: bool,
    pub via: Via,
    /// `None` は、コマンドが実行されたことを表す。
    pub error: Option<ExecError>,
}

impl ExecOutcome {
    /// OS に対してやることがない（say、note、done など）。`Via::Noop` で、イベントなし。
    pub fn noop(posted_t: Option<f64>) -> Self {
        Self {
            events: Vec::new(),
            posted_t,
            injected: false,
            via: Via::Noop,
            error: None,
        }
    }

    /// コマンドは実行されなかった。
    pub fn failed(error: ExecError) -> Self {
        Self {
            error: Some(error),
            ..Self::noop(None)
        }
    }

    pub fn ok(&self) -> bool {
        self.error.is_none()
    }
}

/// コマンドを順に実行する。モード系統ごとに 1 つ実装がある。`vsa-act` の
/// イベント executor（drive）と、`vsa-macos-ax` の background executor。
/// どちらも `live` スイッチを持ち、オフのときは計画と報告（`Via::DryRun`）だけを行い、
/// 何も投稿しない。プランナーのループが見るのは、このトレイトだけ。
#[async_trait]
pub trait CommandSink: Send {
    /// コマンドを 1 つ実行する。`frame` は、コマンドの座標が指すスクリーンショット。
    /// 不正なコマンドでも panic しない。`error` で報告する。
    async fn execute(&mut self, cmd: &ParsedCommand, frame: Option<&Frame>) -> ExecOutcome;
    /// エージェントが現在押しているキーとボタン。
    fn held(&self) -> HeldState;
    /// 押されているものをすべて離す。実行がどう終わっても呼ばれる。
    fn release_all(&mut self) -> Vec<OsEvent>;
}

/// 人が言うであろう名前で、アプリを開く、または前面に出す（フォルダを開く場合もある）。
/// `activate: false` のときは、最前面のアプリからフォーカスを奪ってはならない。
pub trait AppOpener: Send + Sync {
    /// 名前が解決でき、open を依頼できたときは `Ok(())`。
    /// `check_only` は、何も開かずに名前の解決だけを行う（live でないとき）。
    fn open(&self, name: &str, activate: bool, check_only: bool) -> Result<(), String>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exec_error_display_is_the_model_feedback() {
        for (e, want) in [
            (ExecError::Stopped, "stopped"),
            (
                ExecError::StaleTarget("window closed".into()),
                "stale_target: window closed",
            ),
            (ExecError::UnknownElement(12), "unknown element #12"),
            (ExecError::NoElementTable, "no element table this turn"),
            (ExecError::ElementDisabled, "element is disabled"),
            (ExecError::NoMapping, "no frame to map coordinates"),
            (
                ExecError::WrongSink("guide"),
                "guide commands need another executor",
            ),
            (ExecError::Unsupported, "unsupported on this system"),
            (ExecError::Failed("boom".into()), "boom"),
        ] {
            assert_eq!(e.to_string(), want);
        }
    }

    #[test]
    fn noop_and_failed_outcomes() {
        let n = ExecOutcome::noop(Some(1.5));
        assert!(n.ok());
        assert_eq!(
            (n.via, n.posted_t, n.injected),
            (Via::Noop, Some(1.5), false)
        );
        assert!(n.events.is_empty());
        let f = ExecOutcome::failed(ExecError::Stopped);
        assert!(!f.ok());
        assert_eq!(f.error, Some(ExecError::Stopped));
        assert_eq!((f.via, f.posted_t), (Via::Noop, None));
    }
}
