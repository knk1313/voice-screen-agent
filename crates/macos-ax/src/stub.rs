//! macOS 以外の代替実装。公開 API は同じで、何もしない。

use std::sync::Arc;

use async_trait::async_trait;
use vsa_types::{
    AppOpener, CommandSink, ElementSource, ElementTable, ExecError, ExecOutcome, Frame, HeldState,
    OsEvent, ParsedCommand, SessionClock, StopFlag,
};

/// この OS では何も読まない。`table_for` は常に `None`。
#[derive(Debug)]
pub struct AxElementSource {
    pid: i32,
}

impl AxElementSource {
    pub fn new(pid: i32) -> Self {
        Self { pid }
    }

    pub fn pid(&self) -> i32 {
        self.pid
    }
}

#[async_trait]
impl ElementSource for AxElementSource {
    async fn table_for(&self, _frame: &Frame) -> Option<Arc<ElementTable>> {
        None
    }
}

/// この OS では何も実行しない。どのコマンドも `unsupported` で失敗する。`held` と
/// `release_all` がそこまで届くよう、fallback は保持しておく。
pub struct BackgroundExecutor {
    pid: i32,
    fallback: Box<dyn CommandSink>,
}

impl BackgroundExecutor {
    pub fn new(
        pid: i32,
        fallback: Box<dyn CommandSink>,
        _source: Arc<AxElementSource>,
        _opener: Arc<dyn AppOpener>,
        _clock: SessionClock,
        _stop: StopFlag,
        _live: bool,
    ) -> Self {
        Self { pid, fallback }
    }

    /// この OS では何も実行されないので、確認するものがない。
    pub fn with_front_check(self, _front: Arc<dyn Fn() -> Option<i32> + Send + Sync>) -> Self {
        self
    }

    pub fn pid(&self) -> i32 {
        self.pid
    }
}

#[async_trait]
impl CommandSink for BackgroundExecutor {
    async fn execute(&mut self, _cmd: &ParsedCommand, _frame: Option<&Frame>) -> ExecOutcome {
        ExecOutcome::failed(ExecError::Unsupported)
    }

    fn held(&self) -> HeldState {
        self.fallback.held()
    }

    fn release_all(&mut self) -> Vec<OsEvent> {
        self.fallback.release_all()
    }
}

/// この OS では何も読まない。
pub struct DriveElementSource;

impl DriveElementSource {
    pub fn new(_front: Arc<dyn Fn() -> Option<i32> + Send + Sync>) -> Self {
        Self
    }

    pub fn pid(&self) -> Option<i32> {
        None
    }

    pub fn release(&self) {}

    pub fn focused_field(&self) -> Option<vsa_types::FocusedField> {
        None
    }
}

#[async_trait]
impl ElementSource for DriveElementSource {
    async fn table_for(&self, _frame: &Frame) -> Option<Arc<ElementTable>> {
        None
    }
}

/// 要素コマンドは失敗する(この OS にはテーブルがない)。それ以外はすべて `fallback` に
/// 渡すので、dry run はピクセルコマンドをいつもどおり計画する。
pub struct DriveExecutor {
    fallback: Box<dyn CommandSink>,
}

impl DriveExecutor {
    pub fn new(
        fallback: Box<dyn CommandSink>,
        _source: Arc<DriveElementSource>,
        _clock: SessionClock,
        _stop: StopFlag,
        _live: bool,
    ) -> Self {
        Self { fallback }
    }
}

#[async_trait]
impl CommandSink for DriveExecutor {
    async fn execute(&mut self, cmd: &ParsedCommand, frame: Option<&Frame>) -> ExecOutcome {
        if cmd.command.element_id().is_some() {
            return ExecOutcome::failed(ExecError::NoElementTable);
        }
        self.fallback.execute(cmd, frame).await
    }

    fn held(&self) -> HeldState {
        self.fallback.held()
    }

    fn release_all(&mut self) -> Vec<OsEvent> {
        self.fallback.release_all()
    }
}

/// Accessibility は macOS の権限であり、それ以外では付与されない。
pub fn is_trusted(_prompt: bool) -> bool {
    false
}

/// この OS では分からない。
pub fn focused_app_pid() -> Option<i32> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use vsa_types::Command;

    /// 成功する fallback。スタブがこれを呼んではならない。
    struct NoSink;
    #[async_trait]
    impl CommandSink for NoSink {
        async fn execute(&mut self, _: &ParsedCommand, _: Option<&Frame>) -> ExecOutcome {
            ExecOutcome::noop(None)
        }
        fn held(&self) -> HeldState {
            HeldState::default()
        }
        fn release_all(&mut self) -> Vec<OsEvent> {
            Vec::new()
        }
    }

    struct NoOpener;
    impl AppOpener for NoOpener {
        fn open(&self, _: &str, _: bool, _: bool) -> Result<(), String> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn stub_reads_nothing_and_runs_nothing() {
        let source = Arc::new(AxElementSource::new(7));
        let frame = Frame {
            jpeg: bytes::Bytes::new(),
            width: 10,
            height: 10,
            t: 0.0,
            seq: 1,
            display: None,
            changed: true,
            diff: 0.0,
            changed_rect: None,
            changed_in_focus: true,
            label: String::new(),
        };
        assert!(source.table_for(&frame).await.is_none());
        let mut exec = BackgroundExecutor::new(
            7,
            Box::new(NoSink),
            Arc::clone(&source),
            Arc::new(NoOpener),
            SessionClock::new(),
            StopFlag::new(),
            true,
        );
        let cmd = ParsedCommand {
            command: Command::Say { text: "hi".into() },
            line: "say \"hi\"".into(),
            source: None,
            index: 0,
        };
        let out = exec.execute(&cmd, Some(&frame)).await;
        assert_eq!(out.error, Some(ExecError::Unsupported));
        assert!(exec.held().is_empty());
        assert!(exec.release_all().is_empty());
        assert!(!is_trusted(false));
        assert_eq!((source.pid(), exec.pid()), (7, 7));
    }
}
