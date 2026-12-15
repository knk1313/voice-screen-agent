//! Offline heuristic decider: no network, instant, deliberately conservative.
//!
//! Used when no decider key is configured, and as the safety gate's fallback
//! when a remote decider is slow. It is keyword matching, not understanding:
//! when in doubt about risk it errs high.

use std::collections::HashSet;
use std::sync::OnceLock;
use std::time::Instant;

use async_trait::async_trait;
use regex::Regex;
use vsa_types::decide::{
    ADDRESSED_TO_AGENT, Answer, AnswerValue, Decider, NEEDS_REPLAN, Question, QuestionKind,
};
use vsa_types::{ModelError, SharedFrame};

/// ASCII-only classes (`(?-u)`): the crate ships no Unicode tables; the CJK
/// words are plain literals.
fn re(cell: &'static OnceLock<Option<Regex>>, pattern: &str) -> Option<&'static Regex> {
    cell.get_or_init(|| Regex::new(pattern).ok()).as_ref()
}

/// Irreversible, high-risk actions: sending, deleting, paying, credentials.
fn risky() -> Option<&'static Regex> {
    static CELL: OnceLock<Option<Regex>> = OnceLock::new();
    re(
        &CELL,
        r"(?i-u)(\b(send|sent|reply|forward|publish|post|tweet|delete|remove|erase|trash|empty\s+trash|permanently|uninstall|format|rm\s+-rf|drop\s+table|buy|purchase|pay|payment|checkout|place\s+order|order\s+now|transfer|wire|password|passcode|credentials?)\b|送信|削除|購入|支払|決済|送金|パスワード)",
    )
}

/// Actions with some consequence: saving, installing, closing.
fn mild() -> Option<&'static Regex> {
    static CELL: OnceLock<Option<Regex>> = OnceLock::new();
    re(
        &CELL,
        r"(?i-u)(\b(save|download|install|accept|allow|share|invite|reply|forward|close|quit)\b|保存|ダウンロード|インストール|共有|閉じ)",
    )
}

/// Phrasing that sounds like a request to a computer assistant.
fn imperative() -> Option<&'static Regex> {
    static CELL: OnceLock<Option<Regex>> = OnceLock::new();
    re(
        &CELL,
        r"(?i-u)(\b(open|search|click|go\s+to|find|show|type|scroll|close|play|send|write|move|start|stop|can\s+you|could\s+you|please|help\s+me|let'?s)\b|開いて|検索して|クリック|見せて|お願い|してください|起動して)",
    )
}

fn is_match(re: Option<&Regex>, text: &str) -> bool {
    re.is_some_and(|r| r.is_match(text))
}

/// The gate's line for a `press` command, whose argument is a key combo.
const PRESS_LINE: &str = "Proposed action: press ";

/// `text` without the key names of a proposed `press` line: the key called
/// "delete" (Backspace) or "forwarddelete" is not a request to delete
/// something. Any other words still count.
fn without_pressed_keys(text: &str) -> String {
    text.lines()
        .map(|l| match l.strip_prefix(PRESS_LINE) {
            Some(rest) => {
                // The combo is the first word; anything after it stays.
                let after = rest.split_once(char::is_whitespace).map_or("", |(_, a)| a);
                format!("Proposed action: press {after}")
            }
            None => l.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Risk on a `0..=levels-1` scale: the top level for sending, deleting,
/// paying and credentials, the middle for saving, installing and closing,
/// otherwise 0. Key names of a proposed `press` are not words.
pub(crate) fn risk_level(text: &str, levels: u8) -> f64 {
    let text = without_pressed_keys(text);
    let text = text.as_str();
    let top = f64::from(levels.saturating_sub(1));
    if is_match(risky(), text) {
        top
    } else if is_match(mild(), text) {
        (top / 2.0).floor().max(1.0).min(top)
    } else {
        0.0
    }
}

fn words(text: &str) -> HashSet<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Answers every standard question from the text alone. Ignores images, so
/// it reports that it cannot see the screen ([`Decider::sees_screen`]):
/// the gate asks the user about on-screen commands instead of trusting its
/// score, and the brain does not trust its `step_done`.
#[derive(Debug, Clone, Copy, Default)]
pub struct LocalDecider;

impl LocalDecider {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl Decider for LocalDecider {
    fn name(&self) -> &str {
        "local"
    }

    fn sees_screen(&self) -> bool {
        false
    }

    async fn decide(
        &self,
        questions: &[Question],
        text: &str,
        _images: &[SharedFrame],
    ) -> Result<Vec<Answer>, ModelError> {
        let started = Instant::now();
        let text_words = words(text);
        questions
            .iter()
            .map(|q| {
                let value = match &q.kind {
                    QuestionKind::Predicate => AnswerValue::Probability(match q.name.as_str() {
                        ADDRESSED_TO_AGENT if is_match(imperative(), text) => 0.85,
                        ADDRESSED_TO_AGENT => 0.3,
                        NEEDS_REPLAN => 0.1,
                        _ => 0.5,
                    }),
                    QuestionKind::Choice { options } => {
                        // Most words in common with the text; the first option wins ties.
                        let mut best: Option<(&String, usize)> = None;
                        for option in options {
                            let overlap = words(option).intersection(&text_words).count();
                            if best.is_none_or(|(_, n)| overlap > n) {
                                best = Some((option, overlap));
                            }
                        }
                        let Some((choice, _)) = best else {
                            return Err(ModelError::Protocol(format!(
                                "question '{}' has no options to choose from",
                                q.name
                            )));
                        };
                        AnswerValue::Choice(choice.clone())
                    }
                    QuestionKind::Score { levels } => AnswerValue::Score(risk_level(text, *levels)),
                };
                Ok(Answer {
                    name: q.name.clone(),
                    value,
                    latency_ms: started.elapsed().as_secs_f64() * 1000.0,
                    backend: "local".to_owned(),
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_keyword_pattern_compiles_without_unicode_tables() {
        assert!(super::risky().is_some());
        assert!(super::mild().is_some());
        assert!(super::imperative().is_some());
    }

    use super::*;
    use vsa_types::decide;

    /// A generic pick-one question (no standard question uses `Choice`).
    fn choice_question(options: Vec<String>) -> vsa_types::Question {
        vsa_types::Question {
            name: "target".to_owned(),
            kind: vsa_types::QuestionKind::Choice { options },
            instructions: "Which candidate element does the user mean?".to_owned(),
        }
    }

    async fn ask(q: Question, text: &str) -> Answer {
        let mut out = LocalDecider.decide(&[q], text, &[]).await.unwrap();
        out.remove(0)
    }

    #[tokio::test]
    async fn risk_by_keyword() {
        async fn risk(t: &str) -> Answer {
            ask(decide::risk(5), t).await
        }
        assert_eq!(
            risk("Proposed action: click 100 200").await.score(),
            Some(0.0)
        );
        assert_eq!(
            risk("Proposed action: type \"delete everything\"")
                .await
                .score(),
            Some(4.0)
        );
        assert_eq!(
            risk("Target element: button \"Send\"").await.score(),
            Some(4.0)
        );
        assert_eq!(risk("press cmd+s to save").await.score(), Some(2.0));
        assert_eq!(risk("enter the password").await.score(), Some(4.0));
        assert_eq!(risk("購入ボタンを押す").await.score(), Some(4.0));
        assert_eq!(ask(decide::risk(2), "download it").await.score(), Some(1.0));
        assert_eq!(ask(decide::risk(10), "pay now").await.score(), Some(9.0));
    }

    #[test]
    fn pressing_the_delete_key_is_not_top_risk_by_keyword() {
        for line in [
            "Proposed action: press delete",
            "Proposed action: press forwarddelete",
            "Proposed action: press shift+delete",
        ] {
            assert_eq!(risk_level(line, 5), 0.0, "{line}");
        }
        // The task's own words still count, and so does other typed text.
        assert_eq!(
            risk_level("Proposed action: press delete\nTask: delete the draft", 5),
            4.0
        );
        assert_eq!(risk_level("Proposed action: type \"delete\"", 5), 4.0);
        assert_eq!(risk_level("Proposed action: press cmd+s", 5), 0.0);
    }

    #[tokio::test]
    async fn addressed_to_agent_by_phrasing() {
        let a = ask(decide::addressed_to_agent(), "please open Safari").await;
        assert_eq!(a.probability(), Some(0.85));
        let b = ask(
            decide::addressed_to_agent(),
            "yeah I will call you back later",
        )
        .await;
        assert_eq!(b.probability(), Some(0.3));
        let c = ask(decide::addressed_to_agent(), "Safariを開いて").await;
        assert_eq!(c.probability(), Some(0.85));
    }

    #[tokio::test]
    async fn needs_replan_and_other_predicates() {
        assert_eq!(
            ask(decide::needs_replan(), "x").await.probability(),
            Some(0.1)
        );
        assert_eq!(ask(decide::step_done(), "x").await.probability(), Some(0.5));
        assert_eq!(
            ask(decide::intent_complete(), "open safari")
                .await
                .probability(),
            Some(0.5)
        );
    }

    #[tokio::test]
    async fn target_choice_by_word_overlap() {
        let q = choice_question(vec![
            "button Cancel".into(),
            "button Search".into(),
            "link Help".into(),
        ]);
        assert_eq!(
            ask(q.clone(), "click the search button").await.choice(),
            Some("button Search")
        );
        assert_eq!(
            ask(q.clone(), "nothing relevant").await.choice(),
            Some("button Cancel")
        );
        let empty = choice_question(vec![]);
        assert!(LocalDecider.decide(&[empty], "x", &[]).await.is_err());
    }

    #[tokio::test]
    async fn answers_keep_question_order_and_backend() {
        let qs = [
            decide::risk(5),
            decide::addressed_to_agent(),
            decide::needs_replan(),
        ];
        let out = LocalDecider
            .decide(&qs, "delete it please", &[])
            .await
            .unwrap();
        let names: Vec<_> = out.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(
            names,
            [
                decide::RISK,
                decide::ADDRESSED_TO_AGENT,
                decide::NEEDS_REPLAN
            ]
        );
        assert!(out.iter().all(|a| a.backend == "local"));
    }
}
