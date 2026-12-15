//! Final transcripts that arrive while a run is in progress.

use tokio::sync::mpsc;

/// How many transcripts can wait for the brain to read them.
pub(crate) const INBOX_CAP: usize = 32;

/// Push final transcripts (what the user said) into a running brain. They
/// appear in the next turn's context; when the run started from a partial
/// transcript, the first final one that differs replaces the task.
#[derive(Clone, Debug)]
pub struct Inbox {
    tx: mpsc::Sender<String>,
}

impl Inbox {
    pub(crate) fn new(tx: mpsc::Sender<String>) -> Self {
        Self { tx }
    }

    /// False when the brain is gone or 32 transcripts are already waiting
    /// (the transcript is dropped: the inbox is bounded).
    pub fn push(&self, text: impl Into<String>) -> bool {
        self.tx.try_send(text.into()).is_ok()
    }
}
