//! What a typed reply says to the card the agent is waiting on.
//!
//! The window has buttons and a form for this; here the choices are numbered
//! and the reader types. That matters most for an approval, where the daemon
//! takes anything but the exact words of an option for a refusal.

use ginka_protocol::question::{Answers, Question};
use ginka_view::transcript::Block;
use rust_i18n::t;

/// Read by the agent rather than by the reader, so never translated. The
/// window's buttons send the same words.
const PLAN_APPROVED: &str = "Approved. Go ahead with this plan.";
const PLAN_REJECTED: &str = "Not approved. Stop and wait for further instructions.";

/// What a proposed plan can be answered with, in the reader's language.
pub fn plan_options() -> [String; 2] {
    [
        t!("transcript.plan.approve").to_string(),
        t!("transcript.plan.reject").to_string(),
    ]
}

/// The position `typed` names in `options`, by number or by label.
fn pick<T: AsRef<str>>(options: &[T], typed: &str) -> Option<usize> {
    let typed = typed.trim();
    if let Ok(number) = typed.parse::<usize>() {
        return number.checked_sub(1).filter(|index| *index < options.len());
    }
    options
        .iter()
        .position(|option| option.as_ref().trim().to_lowercase() == typed.to_lowercase())
}

/// The answers to one structured question: its choices' labels where they are
/// named, and the words as typed otherwise.
fn answers(question: &Question, typed: &str) -> Vec<String> {
    let labels: Vec<&str> = question
        .options
        .iter()
        .map(|choice| choice.label.as_str())
        .collect();
    let named = |typed: &str| pick(&labels, typed).map(|index| labels[index].to_string());
    if let Some(one) = named(typed) {
        return vec![one];
    }
    if question.multi_select
        && let Some(several) = typed.split([',', '、']).map(named).collect()
    {
        return several;
    }
    vec![typed.trim().to_string()]
}

/// The response that answers `block` with what was `typed`.
///
/// # Errors
///
/// With a message for the reader, when several questions were asked and there
/// is not one line for each: guessing would answer one with another's words.
pub fn response(block: &Block, typed: &str) -> Result<String, String> {
    match block {
        Block::Plan { .. } => Ok(match pick(&plan_options(), typed) {
            Some(0) => PLAN_APPROVED.to_string(),
            Some(_) => PLAN_REJECTED.to_string(),
            None => typed.to_string(),
        }),
        Block::Question {
            questions, options, ..
        } => match questions.as_slice() {
            [] => Ok(pick(options, typed)
                .map_or_else(|| typed.to_string(), |index| options[index].clone())),
            // In words, which is what marks the picked option on the card.
            [only] => Ok(answers(only, typed).join(", ")),
            several => {
                let lines: Vec<&str> = typed
                    .lines()
                    .filter(|line| !line.trim().is_empty())
                    .collect();
                if lines.len() != several.len() {
                    return Err(t!("tui.answer_each", count = several.len()).to_string());
                }
                let answers = several
                    .iter()
                    .zip(lines)
                    .map(|(question, line)| (question.question.clone(), answers(question, line)))
                    .collect();
                Ok(Answers { answers }.encode())
            }
        },
        _ => Ok(typed.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ginka_protocol::question::Choice;

    fn question(text: &str, options: &[&str], multi_select: bool) -> Question {
        Question {
            header: None,
            question: text.into(),
            options: options
                .iter()
                .map(|label| Choice {
                    label: (*label).into(),
                    description: None,
                })
                .collect(),
            multi_select,
        }
    }

    fn card(options: &[&str], questions: Vec<Question>) -> Block {
        Block::Question {
            id: "q".into(),
            question: "?".into(),
            options: options.iter().map(|option| (*option).into()).collect(),
            questions,
            answered: false,
            chosen: None,
        }
    }

    #[test]
    fn an_approval_is_given_by_number_or_by_name_in_the_exact_words() {
        let card = card(&["Allow", "Always allow in this project", "Deny"], vec![]);
        assert_eq!(response(&card, "1").unwrap(), "Allow");
        assert_eq!(response(&card, " allow ").unwrap(), "Allow");
        assert_eq!(response(&card, "3").unwrap(), "Deny");
        // Nothing that is not an option becomes one.
        for other in ["0", "4", "allow it", "no"] {
            assert_eq!(response(&card, other).unwrap(), other);
        }
    }

    #[test]
    fn a_plan_is_approved_by_number_and_otherwise_answered_in_words() {
        let plan = Block::Plan {
            id: "p".into(),
            plan: "do it".into(),
            answered: false,
        };
        assert_eq!(response(&plan, "1").unwrap(), PLAN_APPROVED);
        assert_eq!(response(&plan, "2").unwrap(), PLAN_REJECTED);
        assert_eq!(
            response(&plan, "smaller steps").unwrap(),
            "smaller steps",
            "feedback the agent plans again from"
        );
    }

    #[test]
    fn several_picks_answer_one_question() {
        let many = question("Which?", &["Auth", "Search", "Sync"], true);
        let card = card(&[], vec![many]);
        assert_eq!(response(&card, "1, 3").unwrap(), "Auth, Sync");
        assert_eq!(response(&card, "1, maybe").unwrap(), "1, maybe");
    }

    #[test]
    fn several_questions_take_a_line_each() {
        let card = card(
            &[],
            vec![
                question("Database?", &["SQLite", "Postgres"], false),
                question("Name?", &[], false),
            ],
        );
        let answered = Answers::decode(&response(&card, "2\n\ncomet\n").unwrap()).unwrap();
        assert_eq!(answered.line("Database?").as_deref(), Some("Postgres"));
        assert_eq!(answered.line("Name?").as_deref(), Some("comet"));
        assert!(response(&card, "2").is_err());
    }
}
