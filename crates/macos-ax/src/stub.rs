//! Non-macOS stand-ins: the same public API, doing nothing.

use std::sync::Arc;

use async_trait::async_trait;
use vsa_types::{
    AppOpener, CommandSink, ElementSource, ElementTable, ExecError, ExecOutcome, Frame, HeldState,
    OsEvent, ParsedCommand, SessionClock, StopFlag,
};

/// Reads nothing on this OS: every `table_for` is `None`.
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

/// Runs nothing on this OS: every command fails with `unsupported`. The
/// fallback is kept so `held` and `release_all` still reach it.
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

    /// Nothing runs on this OS, so there is nothing to check.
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

/// Reads nothing on this OS.
pub struct DriveElementSource;

impl DriveElementSource {
    pub fn new(_front: Arc<dyn Fn() -> Option<i32> + Send + Sync>) -> Self {
        Self
    }

    pub fn pid(&self) -> Option<i32> {
        None
    }
}

#[async_trait]
impl ElementSource for DriveElementSource {
    async fn table_for(&self, _frame: &Frame) -> Option<Arc<ElementTable>> {
        None
    }
}

/// Element commands fail (there is never a table on this OS); everything
/// else goes to `fallback`, so a dry run plans pixel commands as usual.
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

/// Accessibility is a macOS permission; elsewhere it is never granted.
pub fn is_trusted(_prompt: bool) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use vsa_types::Command;

    /// A fallback that would succeed: the stub must not call it.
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
