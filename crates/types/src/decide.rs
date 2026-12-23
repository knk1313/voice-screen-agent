//! 判定モデルの契約。高速なバックエンドが返す、範囲を限った型付きの判断。
//!
//! プランナーモデルは計画だけを行う。はい/いいえ、1 つ選ぶ、どのくらい危険か
//! といった素早い質問は [`Decider`] に回す。標準の質問はここで組み立てるので、
//! どのバックエンドにも同じ文面が届く。
//!
//! Question wording follows Freefall (MIT, see NOTICE).

use async_trait::async_trait;

use crate::frame::SharedFrame;
use crate::model::{ModelError, ModelUsage};

#[derive(Clone, Debug, PartialEq)]
pub enum QuestionKind {
    /// 答え: 文が真である確率（0..=1）。
    Predicate,
    /// 答え: 選択肢のうちのちょうど 1 つ。
    Choice { options: Vec<String> },
    /// 答え: 0 から `levels - 1` までの点数。`levels` は 2..=10。
    Score { levels: u8 },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Question {
    pub name: String,
    pub kind: QuestionKind,
    pub instructions: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum AnswerValue {
    Probability(f64),
    Choice(String),
    /// 0 ..= levels-1。小数でもよい。
    Score(f64),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Answer {
    pub name: String,
    pub value: AnswerValue,
    pub latency_ms: f64,
    pub backend: String,
}

impl Answer {
    pub fn probability(&self) -> Option<f64> {
        match self.value {
            AnswerValue::Probability(p) => Some(p),
            _ => None,
        }
    }

    pub fn choice(&self) -> Option<&str> {
        match &self.value {
            AnswerValue::Choice(c) => Some(c),
            _ => None,
        }
    }

    pub fn score(&self) -> Option<f64> {
        match self.value {
            AnswerValue::Score(s) => Some(s),
            _ => None,
        }
    }
}

#[async_trait]
pub trait Decider: Send + Sync {
    fn name(&self) -> &str;
    /// このバックエンドがスクリーンショットを見るかどうか。見ない decider
    /// （オフラインのキーワード判定）は、画面に何があるかでリスクが決まる
    /// コマンドを判定できない。gate はそれらについてユーザーに尋ね、
    /// brain は decider の `step_done` の判定を信用しない。
    fn sees_screen(&self) -> bool {
        true
    }
    /// 質問 1 つにつき答え 1 つを、質問の順に返す。各答えは、その質問の種類に
    /// 合わせる。すべてに答えられないバックエンドは、エラーを返す。
    /// 推測で答えたり、一部だけを返したりしてはならない。
    async fn decide(
        &self,
        questions: &[Question],
        text: &str,
        images: &[SharedFrame],
    ) -> Result<Vec<Answer>, ModelError>;
    /// [`Decider::decide`] と同じ。モデルを呼んだバックエンドは、その使用量も返す。
    async fn decide_with_usage(
        &self,
        questions: &[Question],
        text: &str,
        images: &[SharedFrame],
    ) -> Result<(Vec<Answer>, Option<ModelUsage>), ModelError> {
        Ok((self.decide(questions, text, images).await?, None))
    }
}

pub const ADDRESSED_TO_AGENT: &str = "addressed_to_agent";
pub const CORRECTS_CURRENT: &str = "corrects_current";
pub const INTENT_COMPLETE: &str = "intent_complete";
pub const STEP_DONE: &str = "step_done";
pub const RISK: &str = "risk";
pub const NEEDS_REPLAN: &str = "needs_replan";

fn predicate(name: &str, instructions: &str) -> Question {
    Question {
        name: name.to_owned(),
        kind: QuestionKind::Predicate,
        instructions: instructions.to_owned(),
    }
}

pub fn addressed_to_agent() -> Question {
    predicate(
        ADDRESSED_TO_AGENT,
        "Is this transcript addressed to the computer assistant (not background speech or talking \
         to others)?",
    )
}

/// つけっぱなしのマイクが拾った発話が、いま実行してほしい指示か。`context` は、実行中か直前の
/// 指示の説明(なければ空)。発話そのものは、質問の文ではなく、判定する文として渡す。
pub fn overheard(context: &str) -> Question {
    let mut instructions = String::from(
        "The microphone is always on; this is one transcribed utterance. Does the speaker want \
         this computer-controlling assistant to carry it out on the screen now? A correction of \
         or an addition to its current or previous request counts. Talking to other people, \
         thinking aloud, dictating text, media audio, and fragments do not. If unsure, answer \
         low.",
    );
    if !context.is_empty() {
        instructions.push(' ');
        instructions.push_str(context);
    }
    predicate(ADDRESSED_TO_AGENT, &instructions)
}

/// 聞こえてきた発話が、実行中の指示の訂正か(次の指示なら、実行中の指示が終わってから始める)。
pub fn corrects_current() -> Question {
    predicate(
        CORRECTS_CURRENT,
        "Does this utterance change or cancel the request the assistant is working on now, so that \
         finishing it as it stands would be wrong? A further step or an unrelated new request does \
         not.",
    )
}

pub fn intent_complete() -> Question {
    predicate(
        INTENT_COMPLETE,
        "Partial live transcript (speaker may continue). Does it already state a complete, \
         actionable request to act on now?",
    )
}

pub fn step_done() -> Question {
    predicate(
        STEP_DONE,
        "From the screenshot, has the expected effect already happened?",
    )
}

pub fn risk(levels: u8) -> Question {
    Question {
        name: RISK.to_owned(),
        kind: QuestionKind::Score { levels },
        instructions: "Is this action irreversible and high-risk right now? High ONLY for: \
                       sending message/email/post (Send, or Return in message box), deleting \
                       files/data, purchases/payments, entering passwords/credentials. Low for \
                       everything else: open, navigate, scroll, ordinary typing, draft edit, \
                       save, close/quit, drag, copy/paste."
            .to_owned(),
    }
}

pub fn needs_replan() -> Question {
    predicate(
        NEEDS_REPLAN,
        "Is the plan stale for this screenshot (e.g. unexpected dialog, error, login wall, or \
         different app appeared)?",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Plain;

    #[async_trait]
    impl Decider for Plain {
        fn name(&self) -> &str {
            "plain"
        }
        async fn decide(
            &self,
            _q: &[Question],
            _t: &str,
            _i: &[SharedFrame],
        ) -> Result<Vec<Answer>, ModelError> {
            Ok(Vec::new())
        }
    }

    #[test]
    fn a_decider_sees_the_screen_unless_it_says_otherwise() {
        assert!(Plain.sees_screen());
    }
}
