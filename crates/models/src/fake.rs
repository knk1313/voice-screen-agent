//! Scripted stand-ins for real models, for tests, demos and `fake:` specs.
//!
//! Both fakes are cheap to clone and clones share their recorded calls, so a
//! test can hand a clone to the code under test and keep one to inspect.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::stream;
use vsa_types::decide::{Answer, AnswerValue, Decider, Question, QuestionKind};
use vsa_types::{ChatRequest, ModelError, Provider, SharedFrame, TextStream};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What `fake:<name>` replies with when no script is given.
pub(crate) const DEFAULT_SCRIPT: &str =
    "open \"Safari\"\nwait 500\ndone \"opened Safari (scripted)\"\n";

/// The `fake:demo` script: a harmless dry run for a first start.
pub(crate) const DEMO_SCRIPT: &str = "say \"This is a dry run. I plan every click and key, and post nothing.\"\n\
move 640 360\n\
click 640 360\n\
type \"hello from the demo\"\n\
done \"dry run finished, nothing was sent to your apps\"\n";

/// The `fake:slow` script: never done, each reply after [`SLOW_FIRST_TOKEN`],
/// so a task runs until it is stopped or hits its limits (tests of a busy
/// agent).
pub(crate) const SLOW_SCRIPT: &str = "wait 100\n";
/// The pause before each `fake:slow` reply.
pub(crate) const SLOW_FIRST_TOKEN: Duration = Duration::from_millis(250);

/// One scripted reply of a [`FakeProvider`].
#[derive(Debug, Clone)]
pub enum FakeReply {
    /// Stream this text in small chunks.
    Text(String),
    /// Fail the request before any byte (like an HTTP error).
    Error(ModelError),
    /// Stream this text, then fail mid-stream.
    TextThenError(String, ModelError),
}

impl From<&str> for FakeReply {
    fn from(s: &str) -> Self {
        Self::Text(s.to_owned())
    }
}

impl From<String> for FakeReply {
    fn from(s: String) -> Self {
        Self::Text(s)
    }
}

/// A [`Provider`] that replies from a script.
///
/// Call number `n` (counting from 0) gets reply `n`; the last reply repeats
/// once the script runs out. Text is streamed in chunks of `chunk_chars`
/// characters (never splitting a character), each after `chunk_delay`, and
/// the first after an extra `first_token_delay` that simulates prefill.
/// Every request is recorded.
#[derive(Debug, Clone)]
pub struct FakeProvider {
    name: String,
    replies: Vec<FakeReply>,
    chunk_chars: usize,
    chunk_delay: Duration,
    first_token_delay: Duration,
    requests: Arc<Mutex<Vec<ChatRequest>>>,
}

impl FakeProvider {
    /// A fake named `fake:<model>`. The model `demo` plays [`DEMO_SCRIPT`],
    /// `slow` plays [`SLOW_SCRIPT`] after a pause per reply; anything else
    /// plays [`DEFAULT_SCRIPT`].
    pub fn new(model: &str) -> Self {
        let (script, first_token_delay) = match model {
            "demo" => (DEMO_SCRIPT, Duration::ZERO),
            "slow" => (SLOW_SCRIPT, SLOW_FIRST_TOKEN),
            _ => (DEFAULT_SCRIPT, Duration::ZERO),
        };
        Self {
            name: format!("fake:{model}"),
            replies: vec![FakeReply::Text(script.to_owned())],
            chunk_chars: 7,
            chunk_delay: Duration::ZERO,
            first_token_delay,
            requests: Arc::default(),
        }
    }

    /// Replace the script with these replies, one per call.
    pub fn with_replies<I, R>(mut self, replies: I) -> Self
    where
        I: IntoIterator<Item = R>,
        R: Into<FakeReply>,
    {
        let replies: Vec<FakeReply> = replies.into_iter().map(Into::into).collect();
        if !replies.is_empty() {
            self.replies = replies;
        }
        self
    }

    /// Characters per streamed chunk (at least 1).
    pub fn with_chunk_chars(mut self, n: usize) -> Self {
        self.chunk_chars = n.max(1);
        self
    }

    /// Pause before each chunk.
    pub fn with_chunk_delay(mut self, delay: Duration) -> Self {
        self.chunk_delay = delay;
        self
    }

    /// Extra pause before the first chunk.
    pub fn with_first_token_delay(mut self, delay: Duration) -> Self {
        self.first_token_delay = delay;
        self
    }

    /// Every request received so far, oldest first.
    pub fn requests(&self) -> Vec<ChatRequest> {
        lock(&self.requests).clone()
    }

    /// How many requests were received.
    pub fn call_count(&self) -> usize {
        lock(&self.requests).len()
    }
}

struct FakeStream {
    chunks: std::vec::IntoIter<String>,
    tail_error: Option<ModelError>,
    chunk_delay: Duration,
    first_delay: Duration,
    first: bool,
}

fn chunk_text(text: &str, chars: usize) -> Vec<String> {
    let all: Vec<char> = text.chars().collect();
    all.chunks(chars.max(1))
        .map(|c| c.iter().collect())
        .collect()
}

#[async_trait]
impl Provider for FakeProvider {
    fn name(&self) -> &str {
        &self.name
    }

    async fn stream(&self, request: ChatRequest) -> Result<TextStream, ModelError> {
        let index = {
            let mut seen = lock(&self.requests);
            seen.push(request);
            seen.len() - 1
        };
        let reply = self
            .replies
            .get(index.min(self.replies.len().saturating_sub(1)))
            .cloned()
            .unwrap_or_else(|| FakeReply::Text(String::new()));
        let (text, tail_error) = match reply {
            FakeReply::Text(t) => (t, None),
            FakeReply::Error(e) => return Err(e),
            FakeReply::TextThenError(t, e) => (t, Some(e)),
        };
        let state = FakeStream {
            chunks: chunk_text(&text, self.chunk_chars).into_iter(),
            tail_error,
            chunk_delay: self.chunk_delay,
            first_delay: self.first_token_delay,
            first: true,
        };
        Ok(Box::pin(stream::unfold(state, |mut st| async move {
            let Some(chunk) = st.chunks.next() else {
                return st.tail_error.take().map(|e| (Err(e), st));
            };
            let delay = if st.first {
                st.first = false;
                st.chunk_delay + st.first_delay
            } else {
                st.chunk_delay
            };
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            Some((Ok(chunk), st))
        })))
    }
}

/// One call a [`FakeDecider`] received.
#[derive(Debug, Clone, PartialEq)]
pub struct RecordedDecision {
    pub questions: Vec<Question>,
    pub text: String,
    pub images: usize,
}

/// A [`Decider`] with fixed answers by question name.
///
/// Unset questions get a neutral answer: probability 0.5, the first option,
/// score 0. An answer whose kind does not fit its question is a
/// [`ModelError::Protocol`], so a mis-scripted test fails loudly.
#[derive(Debug, Clone)]
pub struct FakeDecider {
    answers: Vec<(String, AnswerValue)>,
    delay: Duration,
    failure: Option<ModelError>,
    calls: Arc<Mutex<Vec<RecordedDecision>>>,
}

impl Default for FakeDecider {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeDecider {
    pub fn new() -> Self {
        Self {
            answers: Vec::new(),
            delay: Duration::ZERO,
            failure: None,
            calls: Arc::default(),
        }
    }

    fn set(mut self, name: &str, value: AnswerValue) -> Self {
        self.answers.retain(|(n, _)| n != name);
        self.answers.push((name.to_owned(), value));
        self
    }

    /// Answer predicate `name` with probability `p`.
    pub fn with_probability(self, name: &str, p: f64) -> Self {
        self.set(name, AnswerValue::Probability(p))
    }

    /// Answer choice `name` with `choice`.
    pub fn with_choice(self, name: &str, choice: &str) -> Self {
        self.set(name, AnswerValue::Choice(choice.to_owned()))
    }

    /// Answer score `name` with `score`.
    pub fn with_score(self, name: &str, score: f64) -> Self {
        self.set(name, AnswerValue::Score(score))
    }

    /// Wait this long before answering.
    pub fn with_delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }

    /// Fail every call with `error`.
    pub fn failing(mut self, error: ModelError) -> Self {
        self.failure = Some(error);
        self
    }

    /// Every call received so far, oldest first.
    pub fn calls(&self) -> Vec<RecordedDecision> {
        lock(&self.calls).clone()
    }

    /// Names of all questions asked so far, flattened, oldest first.
    pub fn asked(&self) -> Vec<String> {
        lock(&self.calls)
            .iter()
            .flat_map(|c| c.questions.iter().map(|q| q.name.clone()))
            .collect()
    }
}

#[async_trait]
impl Decider for FakeDecider {
    fn name(&self) -> &str {
        "fake"
    }

    async fn decide(
        &self,
        questions: &[Question],
        text: &str,
        images: &[SharedFrame],
    ) -> Result<Vec<Answer>, ModelError> {
        lock(&self.calls).push(RecordedDecision {
            questions: questions.to_vec(),
            text: text.to_owned(),
            images: images.len(),
        });
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
        if let Some(e) = &self.failure {
            return Err(e.clone());
        }
        questions
            .iter()
            .map(|q| {
                let scripted = self
                    .answers
                    .iter()
                    .find(|(n, _)| *n == q.name)
                    .map(|(_, v)| v.clone());
                let value = match (&q.kind, scripted) {
                    (QuestionKind::Predicate, None) => AnswerValue::Probability(0.5),
                    (QuestionKind::Choice { options }, None) => {
                        AnswerValue::Choice(options.first().cloned().unwrap_or_default())
                    }
                    (QuestionKind::Score { .. }, None) => AnswerValue::Score(0.0),
                    (QuestionKind::Predicate, Some(v @ AnswerValue::Probability(_)))
                    | (QuestionKind::Choice { .. }, Some(v @ AnswerValue::Choice(_)))
                    | (QuestionKind::Score { .. }, Some(v @ AnswerValue::Score(_))) => v,
                    (_, Some(_)) => {
                        return Err(ModelError::Protocol(format!(
                            "fake answer for '{}' has the wrong kind",
                            q.name
                        )));
                    }
                };
                Ok(Answer {
                    name: q.name.clone(),
                    value,
                    latency_ms: self.delay.as_secs_f64() * 1000.0,
                    backend: "fake".to_owned(),
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;
    use vsa_types::decide;

    /// A generic pick-one question (no standard question uses `Choice`).
    fn choice_question(options: Vec<String>) -> vsa_types::Question {
        vsa_types::Question {
            name: "target".to_owned(),
            kind: vsa_types::QuestionKind::Choice { options },
            instructions: "Which candidate element does the user mean?".to_owned(),
        }
    }

    fn req(user: &str) -> ChatRequest {
        ChatRequest {
            system: "sys".into(),
            user: user.into(),
            images: vec![],
            max_tokens: 10,
        }
    }

    async fn collect(p: &FakeProvider, user: &str) -> Result<Vec<String>, ModelError> {
        let mut s = p.stream(req(user)).await?;
        let mut out = Vec::new();
        while let Some(item) = s.next().await {
            out.push(item?);
        }
        Ok(out)
    }

    #[tokio::test]
    async fn scripts_by_call_last_repeats_and_records() {
        let p = FakeProvider::new("t")
            .with_replies(["a\n", "b\n"])
            .with_chunk_chars(1);
        assert_eq!(collect(&p, "one").await.unwrap().concat(), "a\n");
        assert_eq!(collect(&p, "two").await.unwrap().concat(), "b\n");
        assert_eq!(collect(&p, "three").await.unwrap().concat(), "b\n");
        assert_eq!(p.call_count(), 3);
        assert_eq!(p.requests()[1].user, "two");
        assert_eq!(p.name(), "fake:t");
    }

    #[tokio::test]
    async fn chunks_by_characters_not_bytes() {
        let p = FakeProvider::new("t")
            .with_replies(["こんにちは"])
            .with_chunk_chars(2);
        assert_eq!(collect(&p, "x").await.unwrap(), ["こん", "にち", "は"]);
    }

    #[tokio::test]
    async fn errors_before_and_during_the_stream() {
        let p = FakeProvider::new("t").with_replies([
            FakeReply::Error(ModelError::Timeout(5)),
            FakeReply::TextThenError("hi".into(), ModelError::Protocol("boom".into())),
        ]);
        assert!(matches!(
            p.stream(req("a")).await,
            Err(ModelError::Timeout(5))
        ));
        let mut s = p.stream(req("b")).await.unwrap();
        let mut got = String::new();
        let mut err = None;
        while let Some(item) = s.next().await {
            match item {
                Ok(t) => got.push_str(&t),
                Err(e) => err = Some(e),
            }
        }
        assert_eq!(got, "hi");
        assert!(matches!(err, Some(ModelError::Protocol(_))));
    }

    #[tokio::test(start_paused = true)]
    async fn delays_use_the_tokio_clock() {
        let p = FakeProvider::new("t")
            .with_replies(["abcd"])
            .with_chunk_chars(2)
            .with_chunk_delay(Duration::from_millis(10))
            .with_first_token_delay(Duration::from_millis(100));
        let start = tokio::time::Instant::now();
        assert_eq!(collect(&p, "x").await.unwrap(), ["ab", "cd"]);
        assert_eq!(start.elapsed(), Duration::from_millis(120));
    }

    #[tokio::test]
    async fn demo_and_default_scripts() {
        let demo = collect(&FakeProvider::new("demo"), "x")
            .await
            .unwrap()
            .concat();
        assert!(demo.contains("move 640 360") && demo.ends_with("\n"));
        let other = collect(&FakeProvider::new("whatever"), "x")
            .await
            .unwrap()
            .concat();
        assert_eq!(other, DEFAULT_SCRIPT);
    }

    #[tokio::test(start_paused = true)]
    async fn the_slow_script_never_finishes_and_pauses_before_each_reply() {
        let slow = FakeProvider::new("slow");
        let start = tokio::time::Instant::now();
        let text = collect(&slow, "x").await.unwrap().concat();
        assert_eq!(text, SLOW_SCRIPT);
        assert!(!text.contains("done"));
        assert_eq!(start.elapsed(), SLOW_FIRST_TOKEN);
    }

    #[tokio::test]
    async fn fake_decider_answers_by_name_and_records() {
        let d = FakeDecider::new()
            .with_probability(decide::STEP_DONE, 0.9)
            .with_score(decide::RISK, 3.0);
        let qs = [
            decide::step_done(),
            decide::risk(5),
            choice_question(vec!["a".into(), "b".into()]),
            decide::needs_replan(),
        ];
        let out = d.decide(&qs, "ctx", &[]).await.unwrap();
        assert_eq!(out[0].probability(), Some(0.9));
        assert_eq!(out[1].score(), Some(3.0));
        assert_eq!(out[2].choice(), Some("a"));
        assert_eq!(out[3].probability(), Some(0.5));
        let calls = d.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].text, "ctx");
        assert_eq!(
            d.asked(),
            [
                decide::STEP_DONE,
                decide::RISK,
                "target",
                decide::NEEDS_REPLAN
            ]
        );
    }

    #[tokio::test]
    async fn fake_decider_wrong_kind_and_failure() {
        let d = FakeDecider::new().with_score(decide::STEP_DONE, 1.0);
        assert!(matches!(
            d.decide(&[decide::step_done()], "", &[]).await,
            Err(ModelError::Protocol(_))
        ));
        let d = FakeDecider::new().failing(ModelError::Timeout(1));
        assert!(matches!(
            d.decide(&[decide::risk(5)], "", &[]).await,
            Err(ModelError::Timeout(1))
        ));
        assert_eq!(d.calls().len(), 1);
    }
}
