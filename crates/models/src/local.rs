//! オフラインのヒューリスティック decider: ネットワーク不要で即答し、意図的に保守的に判定する。
//!
//! decider のキーが設定されていないとき、およびリモートの decider が遅いときの
//! 安全ゲートのフォールバックとして使う。キーワードの照合であって、理解ではない。
//! リスクが判断できないときは高めに倒す。

use std::collections::HashSet;
use std::sync::OnceLock;
use std::time::Instant;

use async_trait::async_trait;
use regex::Regex;
use vsa_types::decide::{
    ADDRESSED_TO_AGENT, Answer, AnswerValue, Decider, NEEDS_REPLAN, Question, QuestionKind,
};
use vsa_types::{ModelError, SharedFrame};

/// ASCII のみのクラス(`(?-u)`)。この crate は Unicode テーブルを同梱しない。
/// CJK の語は、そのままのリテラルで持つ。
fn re(cell: &'static OnceLock<Option<Regex>>, pattern: &str) -> Option<&'static Regex> {
    cell.get_or_init(|| Regex::new(pattern).ok()).as_ref()
}

/// 取り消せない高リスクの操作: 送信、削除、支払い、認証情報。
fn risky() -> Option<&'static Regex> {
    static CELL: OnceLock<Option<Regex>> = OnceLock::new();
    re(
        &CELL,
        r"(?i-u)(\b(send|sent|reply|forward|publish|post|tweet|delete|remove|erase|trash|empty\s+trash|permanently|uninstall|format|rm\s+-rf|drop\s+table|buy|purchase|pay|payment|checkout|place\s+order|order\s+now|transfer|wire|password|passcode|credentials?)\b|送信|削除|購入|支払|決済|送金|パスワード)",
    )
}

/// 何らかの影響がある操作: 保存、インストール、クローズ。
fn mild() -> Option<&'static Regex> {
    static CELL: OnceLock<Option<Regex>> = OnceLock::new();
    re(
        &CELL,
        r"(?i-u)(\b(save|download|install|accept|allow|share|invite|reply|forward|close|quit)\b|保存|ダウンロード|インストール|共有|閉じ)",
    )
}

/// コンピュータのアシスタントへの依頼に聞こえる言い回し。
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

/// `press` コマンドに対するゲートの行。引数はキーの組み合わせである。
const PRESS_LINE: &str = "Proposed action: press ";

/// 提案された `press` の行から、キー名を除いた `text`。"delete"(Backspace)や
/// "forwarddelete" というキーは、何かを削除する依頼ではない。それ以外の語は、
/// そのまま数える。
fn without_pressed_keys(text: &str) -> String {
    text.lines()
        .map(|l| match l.strip_prefix(PRESS_LINE) {
            Some(rest) => {
                // 最初の語が組み合わせで、その後ろにあるものは残す。
                let after = rest.split_once(char::is_whitespace).map_or("", |(_, a)| a);
                format!("Proposed action: press {after}")
            }
            None => l.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `0..=levels-1` の尺度でのリスク。送信、削除、支払い、認証情報は最上位、保存、
/// インストール、クローズは中間、それ以外は 0。提案された `press` のキー名は
/// 語として数えない。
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

/// すべての標準の質問に、テキストだけで答える。画像は無視するので、画面を
/// 見られないと報告する([`Decider::sees_screen`])。そのため、ゲートは画面上の
/// コマンドについて、そのスコアを信用せずユーザーに確認し、brain も `step_done` を
/// 信用しない。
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
                        // テキストと共通する語が最も多いもの。同数なら最初の選択肢が勝つ。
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

    /// 汎用の択一の質問(標準の質問に `Choice` を使うものはない)。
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
        // タスク自身の言葉も数えるし、ほかの typed テキストも数える。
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
