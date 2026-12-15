//! Final transcripts that arrive while a run is in progress.

use tokio::sync::mpsc;

/// Push final transcripts (what the user said) into a running brain. They
/// appear in the next turn's context; when the run started from a partial
/// transcript, the first final one that differs replaces the task.
#[derive(Clone, Debug)]
pub struct Inbox {
    tx: mpsc::UnboundedSender<String>,
}

impl Inbox {
    pub(crate) fn new(tx: mpsc::UnboundedSender<String>) -> Self {
        Self { tx }
    }

    /// False when the brain is gone.
    pub fn push(&self, text: impl Into<String>) -> bool {
        self.tx.send(text.into()).is_ok()
    }
}
