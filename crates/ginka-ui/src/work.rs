//! What a turn's work looks like around its answer.
//!
//! An agent takes dozens of steps to say one thing. Drawn at the same weight
//! they bury it, so the transcript gives them two: a step is one line in a
//! log, and a finished turn folds its log to a single line over the answer.
//! Everything stays one press away.
//!
//! Every block keeps its own place in the virtualized list, drawn or not, so
//! search hits, the prompt outline and scrolling go on counting in blocks.

use std::collections::HashSet;
use std::ops::Range;
use std::path::Path;

use crate::transcript::{ALLOWED, Block};
use ginka_core::settings::Steps;

/// Whether a card is a permission the reader has given. The step it let run
/// says what was done, so there is nothing left for the card to say. One that
/// was refused stays: no step shows it.
///
/// Read from the words chosen, which are the agent's own: a grant worded some
/// other way stays on screen rather than a question disappearing.
fn is_given(block: &Block) -> bool {
    matches!(block, Block::Question { chosen: Some(chosen), questions, .. }
    if questions.is_empty() && {
        let chosen = chosen.to_ascii_lowercase();
        ["allow", "always allow"].iter().any(|word| {
            chosen
                .strip_prefix(word)
                .is_some_and(|rest| !rest.starts_with(char::is_alphanumeric))
        })
    })
}

/// A run of steps longer than this shows only its newest [`RUN_TAIL`].
const RUN_CAP: usize = 7;
/// How many of a long run's steps are shown until it is opened.
const RUN_TAIL: usize = 5;
/// A message this long is an answer wherever in the turn it was said: an
/// agent that writes its report, ticks off a task and adds "Done." has not
/// made "Done." the thing worth reading.
const REPORT_CHARS: usize = 600;

/// How one block of the transcript is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Role {
    /// As itself.
    #[default]
    Shown,
    /// One line of a log of steps.
    Step,
    /// Something the agent said between steps: quieter than an answer, and
    /// without an answer's actions.
    Aside,
    /// The last thing said in a finished turn. Its actions are on the turn's
    /// own line, under it.
    Answer,
    /// Not drawn.
    Folded,
}

/// A line drawn above a block, standing for the ones that are not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Heading {
    /// A finished turn's work, by the turn's number.
    Work {
        /// Which turn.
        turn: u32,
        /// The block its `TurnEnd` is, which the turn's timing is kept under.
        end: usize,
        /// How many steps it took.
        steps: usize,
        /// How many of them failed.
        failed: usize,
        /// Whether the work is open under this line.
        open: bool,
    },
    /// The older steps of a long run.
    Earlier {
        /// The run's first block, which names it.
        run: usize,
        /// How many steps are not shown.
        hidden: usize,
    },
    /// What the turn still going has done so far and the reader chose not to
    /// have shown.
    SoFar {
        /// The turn's first block, which names it.
        run: usize,
        /// How many steps it has taken.
        steps: usize,
        /// How many of them failed.
        failed: usize,
        /// Whether they are open under this line.
        open: bool,
    },
}

/// One block's place in the layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Place {
    /// How the block is drawn.
    pub role: Role,
    /// The line above it, if it carries one.
    pub heading: Option<Heading>,
}

/// What the reader has opened.
#[derive(Debug, Clone, Default)]
pub struct Opened {
    /// Finished turns whose work is showing, by number.
    pub turns: HashSet<u32>,
    /// Long runs showing every step, by their first block, and the turn still
    /// going, by its own.
    pub runs: HashSet<usize>,
    /// Steps showing their output, by block.
    pub steps: HashSet<usize>,
}

impl Opened {
    /// Open whatever hides block `index`, for a search hit inside it.
    pub fn reveal(&mut self, blocks: &[Block], index: usize) {
        match turns(blocks)
            .into_iter()
            .find(|(range, _)| range.contains(&index))
        {
            Some((_, Some((turn, _)))) => {
                self.turns.insert(turn);
            }
            Some((range, None)) => {
                self.runs.insert(range.start);
            }
            None => {}
        }
        if is_step(blocks.get(index)) {
            self.runs.insert(run_start(blocks, index));
            self.steps.insert(index);
        }
    }
}

fn is_step(block: Option<&Block>) -> bool {
    matches!(block, Some(Block::Tool { .. } | Block::Reasoning { .. }))
}

fn run_start(blocks: &[Block], index: usize) -> usize {
    (0..index)
        .rev()
        .take_while(|at| is_step(blocks.get(*at)))
        .last()
        .unwrap_or(index)
}

/// A finished turn's number, and the block its `TurnEnd` is.
type End = (u32, usize);

/// Each turn's blocks, its `TurnEnd` included, and that end's turn and index.
/// The last range has none while its turn is still going.
fn turns(blocks: &[Block]) -> Vec<(Range<usize>, Option<End>)> {
    let mut found = Vec::new();
    let mut start = 0;
    for (index, block) in blocks.iter().enumerate() {
        if let Block::TurnEnd { turn, .. } = block {
            found.push((start..index + 1, Some((*turn, index))));
            start = index + 1;
        }
    }
    if start < blocks.len() {
        found.push((start..blocks.len(), None));
    }
    found
}

/// Lay a transcript out: one place per block. `shown` is how much of a turn
/// still going the reader wants to see.
pub fn layout(blocks: &[Block], opened: &Opened, shown: Steps) -> Vec<Place> {
    let mut places = vec![Place::default(); blocks.len()];
    for (range, end) in turns(blocks) {
        let worked = blocks[range.clone()].iter().any(|block| {
            is_step(Some(block)) || matches!(block, Block::Subagent { .. } | Block::Tasks { .. })
        });
        let answer = range
            .clone()
            .rev()
            .find(|index| matches!(blocks[*index], Block::Assistant { .. }))
            // In a turn still going, what it said before its latest step was
            // on the way to an answer.
            .filter(|said| end.is_some() || !(*said..range.end).any(|at| is_step(blocks.get(at))));
        for index in range.clone() {
            places[index].role = match &blocks[index] {
                block if is_given(block) => Role::Folded,
                Block::Tool { .. } | Block::Reasoning { .. } => Role::Step,
                Block::Assistant { .. } if end.is_some() && answer == Some(index) => Role::Answer,
                Block::Assistant { text }
                    if worked && answer != Some(index) && text.chars().count() < REPORT_CHARS =>
                {
                    Role::Aside
                }
                _ => Role::Shown,
            };
        }
        match end {
            Some((turn, end)) if worked => {
                let open = opened.turns.contains(&turn);
                let (mut first, mut steps, mut failed) = (None, 0, 0);
                for index in range {
                    let folds = match &blocks[index] {
                        Block::Tool { name, is_error, .. } => {
                            // A standing approval let a step run; it is not one.
                            steps += usize::from(name != ALLOWED);
                            failed += usize::from(*is_error);
                            true
                        }
                        Block::Reasoning { .. } | Block::Tasks { .. } => true,
                        Block::Subagent { is_error, .. } => {
                            steps += 1;
                            failed += usize::from(*is_error);
                            true
                        }
                        Block::Assistant { .. } => places[index].role == Role::Aside,
                        // What the reader said, was asked or has to act on
                        // is the conversation, not the work.
                        _ => false,
                    };
                    if folds {
                        first.get_or_insert(index);
                        if !open {
                            places[index].role = Role::Folded;
                        }
                    }
                }
                if let Some(first) = first {
                    places[first].heading = Some(Heading::Work {
                        turn,
                        end,
                        steps,
                        failed,
                        open,
                    });
                }
            }
            None if shown != Steps::All => quieten(blocks, range, opened, shown, &mut places),
            _ => cap_runs(blocks, range, opened, &mut places),
        }
    }
    places
}

/// Fold what a turn still going has done, as far as `shown` asks for it.
///
/// What the agent says is not known to be its answer until the turn ends, so
/// with [`Steps::Hidden`] a short message waits for that: shown at once, it
/// would vanish with the next step. One as long as a report is shown, as it
/// will be afterwards.
fn quieten(
    blocks: &[Block],
    range: Range<usize>,
    opened: &Opened,
    shown: Steps,
    places: &mut [Place],
) {
    let run = range.start;
    let open = opened.runs.contains(&run);
    let (mut first, mut steps, mut failed) = (None, 0, 0);
    for index in range {
        let folds = match &blocks[index] {
            Block::Tool {
                name,
                is_error,
                output,
                ..
            } => {
                steps += usize::from(name != ALLOWED);
                failed += usize::from(*is_error);
                shown == Steps::Hidden || (output.is_some() && !is_error)
            }
            Block::Subagent { is_error, .. } => {
                steps += 1;
                failed += usize::from(*is_error);
                shown == Steps::Hidden
            }
            Block::Reasoning { .. } => true,
            Block::Tasks { .. } => shown == Steps::Hidden,
            Block::Assistant { text } => {
                shown == Steps::Hidden && text.chars().count() < REPORT_CHARS
            }
            _ => false,
        };
        if folds {
            first.get_or_insert(index);
            if !open {
                places[index].role = Role::Folded;
            }
        }
    }
    if let Some(first) = first {
        places[first].heading = Some(Heading::SoFar {
            run,
            steps,
            failed,
            open,
        });
    }
}

/// Hide the older steps of every long run nobody has opened.
fn cap_runs(blocks: &[Block], range: Range<usize>, opened: &Opened, places: &mut [Place]) {
    let mut at = range.start;
    while at < range.end {
        let run = at;
        while at < range.end && is_step(blocks.get(at)) {
            at += 1;
        }
        let length = at - run;
        if length > RUN_CAP && !opened.runs.contains(&run) {
            let hidden = length - RUN_TAIL;
            for place in &mut places[run..run + hidden] {
                place.role = Role::Folded;
            }
            places[run].heading = Some(Heading::Earlier { run, hidden });
        }
        at = at.max(run + 1);
    }
}

/// The first place where two layouts of one transcript differ, so a list
/// measures again from there and no earlier.
pub fn first_change(old: &[Place], new: &[Place]) -> Option<usize> {
    let shared = old.len().min(new.len());
    (0..shared).find(|index| old[*index] != new[*index])
}

/// The answer the turn ending at `end` gave, if it gave one.
pub fn answer_before(blocks: &[Block], end: usize) -> Option<usize> {
    blocks[..end.min(blocks.len())]
        .iter()
        .enumerate()
        .rev()
        .take_while(|(_, block)| !matches!(block, Block::TurnEnd { .. }))
        .find(|(_, block)| matches!(block, Block::Assistant { .. }))
        .map(|(index, _)| index)
}

/// The kinds of step the turn ending at `end` took, each once, in the order
/// it first took them.
pub fn kinds(blocks: &[Block], end: usize) -> Vec<&str> {
    let end = end.min(blocks.len());
    let start = blocks[..end]
        .iter()
        .rposition(|block| matches!(block, Block::TurnEnd { .. }))
        .map_or(0, |index| index + 1);
    let mut found: Vec<&str> = Vec::new();
    for block in &blocks[start..end] {
        if let Block::Tool { name, .. } = block
            && name != ALLOWED
            && !found.contains(&name.as_str())
        {
            found.push(name);
        }
    }
    found
}

/// The files the turn ending at `end` changed, relative to `worktree` where
/// they are inside it, in the order it first touched them.
///
/// Read from the titles of the edits that succeeded. An edit whose agent gave
/// it a sentence for a title names no file and is left out.
pub fn changed_files(blocks: &[Block], end: usize, worktree: &Path) -> Vec<String> {
    let mut files: Vec<String> = Vec::new();
    let start = blocks[..end.min(blocks.len())]
        .iter()
        .rposition(|block| matches!(block, Block::TurnEnd { .. }))
        .map_or(0, |index| index + 1);
    for block in &blocks[start..end.min(blocks.len())] {
        let Block::Tool {
            name,
            input,
            output: Some(_),
            is_error: false,
            ..
        } = block
        else {
            continue;
        };
        if name != "edit" {
            continue;
        }
        for path in input.split(", ").filter(|path| is_path(path)) {
            let path = relative(path, worktree);
            if !files.iter().any(|known| known == path) {
                files.push(path.to_string());
            }
        }
    }
    files
}

/// Whether a step's title is a path rather than a command or a sentence.
pub fn is_path(title: &str) -> bool {
    !title.is_empty()
        && !title.contains(char::is_whitespace)
        && !title.contains("://")
        && (title.contains('/')
            || title
                .rsplit_once('.')
                .is_some_and(|(_, end)| !end.is_empty()))
}

/// A path as the reader knows it: without the worktree's own prefix.
pub fn relative<'a>(title: &'a str, worktree: &Path) -> &'a str {
    Path::new(title)
        .strip_prefix(worktree)
        .ok()
        .and_then(Path::to_str)
        .filter(|rest| !rest.is_empty())
        .unwrap_or(title)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(text: &str) -> Block {
        Block::Assistant { text: text.into() }
    }

    fn step(name: &str, input: &str, is_error: bool) -> Block {
        Block::Tool {
            id: String::new(),
            name: name.into(),
            input: input.into(),
            output: Some(String::new()),
            is_error,
        }
    }

    fn asked() -> Block {
        Block::User { text: "go".into() }
    }

    fn card(chosen: Option<&str>) -> Block {
        Block::Question {
            id: "q".into(),
            question: "Codex wants to run:\nls".into(),
            options: vec!["Allow".into(), "Deny".into()],
            questions: Vec::new(),
            answered: chosen.is_some(),
            chosen: chosen.map(str::to_string),
        }
    }

    #[test]
    fn a_permission_given_leaves_nothing_and_one_open_or_refused_stays() {
        let role =
            |chosen| layout(&[asked(), card(chosen)], &Opened::default(), Steps::All)[1].role;
        assert_eq!(role(Some("Allow")), Role::Folded);
        assert_eq!(role(Some("Allow for this session")), Role::Folded);
        assert_eq!(role(Some("Always allow in this project")), Role::Folded);
        assert_eq!(role(None), Role::Shown);
        assert_eq!(role(Some("Deny")), Role::Shown);
        assert_eq!(role(Some("SQLite")), Role::Shown);
        assert_eq!(role(Some("Allowlist")), Role::Shown);
    }

    fn end(turn: u32) -> Block {
        Block::TurnEnd {
            turn,
            seq: 0,
            provider: None,
            model: None,
            reasoning_effort: None,
            service_tier: None,
        }
    }

    fn roles(blocks: &[Block], opened: &Opened) -> Vec<Role> {
        layout(blocks, opened, Steps::All)
            .into_iter()
            .map(|place| place.role)
            .collect()
    }

    #[test]
    fn a_turn_names_each_kind_of_step_once_and_no_other_turns() {
        let blocks = [
            asked(),
            step("edit", "earlier", false),
            end(1),
            asked(),
            step("search", "x", false),
            step(ALLOWED, "test", false),
            step("command", "test", true),
            step("search", "y", false),
            end(2),
        ];
        assert_eq!(kinds(&blocks, 8), ["search", "command"]);
        assert_eq!(kinds(&blocks, 2), ["edit"]);
        assert!(kinds(&blocks, 0).is_empty());
        assert_eq!(kinds(&blocks, 99), Vec::<&str>::new());
    }

    #[test]
    fn a_finished_turn_is_its_prompt_one_line_and_its_answer() {
        let blocks = [
            asked(),
            said("I'll look first."),
            step("search", "x", false),
            step(ALLOWED, "test", false),
            step("run", "test", true),
            said("Done."),
            end(1),
        ];
        let places = layout(&blocks, &Opened::default(), Steps::All);
        use Role::*;
        assert_eq!(
            places.iter().map(|place| place.role).collect::<Vec<_>>(),
            [Shown, Folded, Folded, Folded, Folded, Answer, Shown]
        );
        assert_eq!(
            places[1].heading,
            Some(Heading::Work {
                turn: 1,
                end: 6,
                steps: 2,
                failed: 1,
                open: false
            })
        );

        let mut opened = Opened::default();
        opened.turns.insert(1);
        assert_eq!(
            roles(&blocks, &opened),
            [Shown, Aside, Step, Step, Step, Answer, Shown]
        );
    }

    #[test]
    fn a_turn_still_going_shows_its_steps_and_folds_nothing() {
        let blocks = [asked(), said("Looking."), step("run", "a", false)];
        assert_eq!(
            roles(&blocks, &Opened::default()),
            [Role::Shown, Role::Aside, Role::Step]
        );
        // What it is saying now may be the answer.
        let blocks = [asked(), step("run", "a", false), said("It is")];
        assert_eq!(roles(&blocks, &Opened::default())[2], Role::Shown);
    }

    #[test]
    fn a_turn_that_only_answered_has_nothing_to_fold() {
        let blocks = [asked(), said("Four."), end(1)];
        assert!(
            layout(&blocks, &Opened::default(), Steps::All)
                .iter()
                .all(|place| place.heading.is_none() && place.role != Role::Folded)
        );
    }

    #[test]
    fn what_the_reader_was_asked_and_what_went_wrong_stay() {
        let blocks = [
            asked(),
            step("run", "a", false),
            Block::Plan {
                id: "p".into(),
                plan: "1.".into(),
                answered: true,
            },
            asked(),
            Block::Outcome {
                state: ginka_protocol::SessionState::Failed,
                summary: None,
            },
            end(1),
        ];
        use Role::*;
        assert_eq!(
            roles(&blocks, &Opened::default()),
            [Shown, Folded, Shown, Shown, Shown, Shown]
        );
    }

    #[test]
    fn a_report_is_not_hidden_by_a_last_word_after_it() {
        let blocks = [
            asked(),
            step("run", "a", false),
            said(&"word ".repeat(200)),
            step("run", "b", false),
            said("Done."),
            end(1),
        ];
        assert_eq!(roles(&blocks, &Opened::default())[2], Role::Shown);
    }

    #[test]
    fn a_long_run_shows_its_newest_steps_until_it_is_opened() {
        let mut blocks = vec![asked()];
        blocks.extend((0..9).map(|n| step("run", &n.to_string(), false)));
        let places = layout(&blocks, &Opened::default(), Steps::All);
        assert_eq!(
            places[1].heading,
            Some(Heading::Earlier { run: 1, hidden: 4 })
        );
        assert!(places[1..5].iter().all(|place| place.role == Role::Folded));
        assert!(places[5..].iter().all(|place| place.role == Role::Step));

        let mut opened = Opened::default();
        opened.runs.insert(1);
        assert!(!roles(&blocks, &opened).contains(&Role::Folded));
        // One or two lines are not worth a press to see.
        blocks.truncate(1 + RUN_CAP);
        assert!(!roles(&blocks, &Opened::default()).contains(&Role::Folded));
    }

    #[test]
    fn a_turn_still_going_shows_as_much_as_was_asked_for() {
        let mut running = step("run", "cargo test", false);
        if let Block::Tool { output, .. } = &mut running {
            *output = None;
        }
        let mut blocks = vec![
            asked(),
            said("Let me look."),
            step("run", "ls", false),
            step("run", "false", true),
            running,
            said("Nearly there."),
        ];
        let roles = |blocks: &[Block], opened: &Opened, shown| -> Vec<Role> {
            layout(blocks, opened, shown)
                .into_iter()
                .map(|place| place.role)
                .collect()
        };
        let (none, folded) = (Opened::default(), Role::Folded);
        assert_eq!(
            roles(&blocks, &none, Steps::Failed),
            [
                Role::Shown,
                Role::Aside,
                folded,
                Role::Step,
                Role::Step,
                Role::Shown
            ]
        );
        assert_eq!(
            roles(&blocks, &none, Steps::Hidden),
            [Role::Shown, folded, folded, folded, folded, folded]
        );
        assert_eq!(
            layout(&blocks, &none, Steps::Hidden)[1].heading,
            Some(Heading::SoFar {
                run: 0,
                steps: 3,
                failed: 1,
                open: false
            })
        );

        // A hit in it, or a press on the line, opens all of it.
        let mut opened = Opened::default();
        opened.reveal(&blocks, 5);
        assert_eq!(
            roles(&blocks, &opened, Steps::Hidden),
            roles(&blocks, &none, Steps::All)
        );

        blocks[5] = said(&"long ".repeat(200));
        assert_eq!(roles(&blocks, &none, Steps::Hidden)[5], Role::Shown);
        // Once it is over the setting has nothing more to say.
        blocks.push(end(1));
        assert_eq!(
            layout(&blocks, &none, Steps::Hidden),
            layout(&blocks, &none, Steps::All)
        );
    }

    #[test]
    fn a_search_hit_opens_what_hides_it() {
        let mut blocks = vec![asked(), step("run", "a", false), said("Done."), end(1)];
        blocks.push(asked());
        blocks.extend((0..9).map(|n| step("run", &n.to_string(), false)));
        for hit in [1, 6] {
            let mut opened = Opened::default();
            assert_eq!(roles(&blocks, &opened)[hit], Role::Folded);
            opened.reveal(&blocks, hit);
            assert_eq!(roles(&blocks, &opened)[hit], Role::Step);
            assert!(opened.steps.contains(&hit));
        }
    }

    #[test]
    fn finishing_a_turn_changes_the_layout_from_where_its_work_began() {
        let mut blocks = vec![asked(), step("run", "a", false), said("Done.")];
        let before = layout(&blocks, &Opened::default(), Steps::All);
        blocks.push(end(1));
        let after = layout(&blocks, &Opened::default(), Steps::All);
        assert_eq!(first_change(&before, &after), Some(1));
        assert_eq!(first_change(&after, &after), None);
    }

    #[test]
    fn a_turns_files_are_its_own_named_once_and_from_the_worktree() {
        let blocks = [
            step("edit", "/w/tree/before.rs", false),
            end(1),
            step("edit", "/w/tree/src/a.rs", false),
            step("edit", "src/a.rs, src/b.rs", false),
            step("edit", "src/refused.rs", true),
            step("edit", "Tidy the imports", false),
            step("run", "src/not-an-edit.sh", false),
            said("Done."),
            end(2),
        ];
        assert_eq!(
            changed_files(&blocks, 8, Path::new("/w/tree")),
            ["src/a.rs", "src/b.rs"]
        );
        assert_eq!(answer_before(&blocks, 8), Some(7));
        assert_eq!(answer_before(&blocks, 1), None);
    }
}
