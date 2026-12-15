//! The decision-model contract: bounded, typed judgments from a fast backend.
//!
//! The planner model only plans. Quick yes/no, pick-one and how-risky
//! questions go to a [`Decider`]. The standard questions are built here so
//! every backend sees identical wording.
//!
//! Question wording follows Freefall (MIT, see NOTICE).

use async_trait::async_trait;

use crate::frame::SharedFrame;
use crate::model::ModelError;

#[derive(Clone, Debug, PartialEq)]
pub enum QuestionKind {
    /// Answer: a probability 0..=1 that the statement is true.
    Predicate,
    /// Answer: exactly one of the options.
    Choice { options: Vec<String> },
    /// Answer: a score from 0 to `levels - 1`. `levels` is 2..=10.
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
    /// 0 ..= levels-1, may be fractional.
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
    /// Whether this backend looks at the screenshot. A decider that does
    /// not (offline keyword heuristics) cannot judge commands whose risk
    /// depends on what is on screen; the gate asks the user about those
    /// instead, and the brain does not trust its `step_done` verdict.
    fn sees_screen(&self) -> bool {
        true
    }
    /// One answer per question, in question order, each of the question's
    /// kind. A backend that cannot answer all of them returns an error; it
    /// never guesses or returns a partial list.
    async fn decide(
        &self,
        questions: &[Question],
        text: &str,
        images: &[SharedFrame],
    ) -> Result<Vec<Answer>, ModelError>;
}

pub const ADDRESSED_TO_AGENT: &str = "addressed_to_agent";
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
        "Is this transcript chunk a request or instruction addressed to the computer \
         assistant (as opposed to background talk, a phone call, or the user talking \
         to someone else)?",
    )
}

pub fn intent_complete() -> Question {
    predicate(
        INTENT_COMPLETE,
        "This is a partial live transcript; the speaker may still be talking. Does it \
         already contain a complete, actionable request (what to do and on what), so an \
         assistant could start acting now without waiting for the rest?",
    )
}

pub fn step_done() -> Question {
    predicate(
        STEP_DONE,
        "Looking at the latest screenshot, has the expected effect described in the \
         text happened?",
    )
}

pub fn risk(levels: u8) -> Question {
    Question {
        name: RISK.to_owned(),
        kind: QuestionKind::Score { levels },
        instructions: "Is executing this computer action right now irreversible and \
                       high-risk? High only for: sending a message, email or post (pressing \
                       Send, or Return in a message box), deleting files or data, purchases \
                       and payments, entering a password or other credentials. Everything \
                       else is low, even when it changes something: opening, navigating, \
                       scrolling, typing into ordinary fields, editing a draft, saving, \
                       closing or quitting an app, dragging, copying, pasting."
            .to_owned(),
    }
}

pub fn needs_replan() -> Question {
    predicate(
        NEEDS_REPLAN,
        "Given the latest screenshot and the plan in the text, is the plan stale (the \
         screen changed in a way that makes the remaining steps wrong, e.g. a dialog, \
         error, login wall or a different app appeared)?",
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
