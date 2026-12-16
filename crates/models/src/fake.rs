//! 実モデルの代わりに使う、台本どおりに動く代役。テスト、デモ、`fake:` spec で使う。
//!
//! どちらの fake も clone が軽く、clone は記録した呼び出しを共有する。そのため、
//! テストは clone をテスト対象のコードに渡し、自分用に1つ残して中身を検査できる。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::stream;
use vsa_types::decide::{Answer, AnswerValue, Decider, Question, QuestionKind};
use vsa_types::{ChatRequest, ModelError, ModelUsage, Provider, SharedFrame, TextStream};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 台本を指定しないとき、`fake:<name>` が返す内容。
pub(crate) const DEFAULT_SCRIPT: &str =
    "open \"Safari\"\nwait 500\ndone \"opened Safari (scripted)\"\n";

/// `fake:demo` の台本。初回起動向けの、害のないドライラン。
pub(crate) const DEMO_SCRIPT: &str = "say \"This is a dry run. I plan every click and key, and post nothing.\"\n\
move 640 360\n\
click 640 360\n\
type \"hello from the demo\"\n\
done \"dry run finished, nothing was sent to your apps\"\n";

/// `fake:slow` の台本。終わらず、返信のたびに [`SLOW_FIRST_TOKEN`] だけ待つ。
/// そのため、タスクは停止されるか上限に達するまで動き続ける(忙しいエージェントの
/// テスト用)。
pub(crate) const SLOW_SCRIPT: &str = "wait 100\n";
/// `fake:slow` が返信するたびに入れる待ち時間。
pub(crate) const SLOW_FIRST_TOKEN: Duration = Duration::from_millis(250);

/// [`FakeProvider`] の返信1回分の台本。
#[derive(Debug, Clone)]
pub enum FakeReply {
    /// このテキストを小さなチャンクに分けてストリームする。
    Text(String),
    /// 1バイトも送らずにリクエストを失敗させる(HTTP エラーのように)。
    Error(ModelError),
    /// このテキストをストリームしたあと、途中で失敗させる。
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

/// 台本どおりに返信する [`Provider`]。
///
/// n 番目(0 から数える)の呼び出しには n 番目の返信を返し、台本を使い切ったら
/// 最後の返信を繰り返す。テキストは `chunk_chars` 文字ずつ(文字は分割しない)、
/// `chunk_delay` を置いてストリームし、最初のチャンクの前には、prefill を模した
/// `first_token_delay` を追加で置く。すべてのリクエストを記録する。
#[derive(Debug, Clone)]
pub struct FakeProvider {
    name: String,
    replies: Vec<FakeReply>,
    chunk_chars: usize,
    chunk_delay: Duration,
    first_token_delay: Duration,
    requests: Arc<Mutex<Vec<ChatRequest>>>,
    usage: Option<ModelUsage>,
    warm_ups: Arc<AtomicUsize>,
}

impl FakeProvider {
    /// `fake:<model>` という名前の fake。モデル `demo` は [`DEMO_SCRIPT`] を、`slow` は
    /// 返信ごとに間を置いて [`SLOW_SCRIPT`] を再生し、それ以外は [`DEFAULT_SCRIPT`]
    /// を再生する。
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
            usage: None,
            warm_ups: Arc::default(),
        }
    }

    /// 返信のたびに、リクエストの使用量の書き込み先へ `usage` を書く。
    pub fn with_usage(mut self, usage: ModelUsage) -> Self {
        self.usage = Some(usage);
        self
    }

    /// `warm_up` が呼ばれた回数。
    pub fn warm_up_count(&self) -> usize {
        self.warm_ups.load(Ordering::SeqCst)
    }

    /// 台本を、呼び出し1回につき1つのこれらの返信に置き換える。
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

    /// ストリームの1チャンクあたりの文字数(1以上)。
    pub fn with_chunk_chars(mut self, n: usize) -> Self {
        self.chunk_chars = n.max(1);
        self
    }

    /// 各チャンクの前の待ち時間。
    pub fn with_chunk_delay(mut self, delay: Duration) -> Self {
        self.chunk_delay = delay;
        self
    }

    /// 最初のチャンクの前に追加する待ち時間。
    pub fn with_first_token_delay(mut self, delay: Duration) -> Self {
        self.first_token_delay = delay;
        self
    }

    /// これまでに受け取ったすべてのリクエスト。古い順。
    pub fn requests(&self) -> Vec<ChatRequest> {
        lock(&self.requests).clone()
    }

    /// 受け取ったリクエストの数。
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

    async fn warm_up(&self) -> Option<f64> {
        self.warm_ups.fetch_add(1, Ordering::SeqCst);
        None
    }

    async fn stream(&self, request: ChatRequest) -> Result<TextStream, ModelError> {
        if let (Some(slot), Some(usage)) = (&request.usage, &self.usage) {
            let usage = usage.clone();
            slot.update(|u| *u = usage);
        }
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

/// [`FakeDecider`] が受け取った1回分の呼び出し。
#[derive(Debug, Clone, PartialEq)]
pub struct RecordedDecision {
    pub questions: Vec<Question>,
    pub text: String,
    pub images: usize,
}

/// 質問名ごとに固定の答えを返す [`Decider`]。
///
/// 設定していない質問には、中立の答えを返す。確率は 0.5、選択肢は最初のもの、
/// スコアは 0。質問の種類に合わない答えは [`ModelError::Protocol`] になるので、
/// 台本の書き間違えたテストは、はっきり失敗する。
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

    /// predicate `name` に、確率 `p` で答える。
    pub fn with_probability(self, name: &str, p: f64) -> Self {
        self.set(name, AnswerValue::Probability(p))
    }

    /// 選択式の質問 `name` に、`choice` で答える。
    pub fn with_choice(self, name: &str, choice: &str) -> Self {
        self.set(name, AnswerValue::Choice(choice.to_owned()))
    }

    /// スコアの質問 `name` に、`score` で答える。
    pub fn with_score(self, name: &str, score: f64) -> Self {
        self.set(name, AnswerValue::Score(score))
    }

    /// 答える前に、この時間だけ待つ。
    pub fn with_delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }

    /// すべての呼び出しを `error` で失敗させる。
    pub fn failing(mut self, error: ModelError) -> Self {
        self.failure = Some(error);
        self
    }

    /// これまでに受け取ったすべての呼び出し。古い順。
    pub fn calls(&self) -> Vec<RecordedDecision> {
        lock(&self.calls).clone()
    }

    /// これまでに尋ねられたすべての質問の名前を、平らにしたもの。古い順。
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

    /// 汎用の択一の質問(標準の質問に `Choice` を使うものはない)。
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
            effort: None,
            no_thinking: false,
            usage: None,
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
