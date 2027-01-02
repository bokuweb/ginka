//! One conversation, laid out for a grid and scrolled.
//!
//! Only the blocks on screen are ever laid out (`AGENTS.md` rule 5): the
//! position is a block and a row inside it rather than a row count from the
//! top, so nothing has to measure a long transcript to show the end of it.

use crate::answer::plan_options;
use crate::style::{Style, paint};
use crate::text::{cut, pad, sanitize, truncate, width, wrap};
use ginka_protocol::model::{SessionState, TranscriptEntry};
use ginka_protocol::question::{Answers, Question};
use ginka_protocol::{SessionId, TaskStatus};
use ginka_view::transcript::{
    Applied, Block, Transcript, duration_label, head_of, task_progress, turn_provenance,
};
use rust_i18n::t;

/// Lines of a tool's output shown before the rest is counted instead.
const OUTPUT_LINES: usize = 5;
/// Lines of reasoning shown before the rest is counted instead.
const REASONING_LINES: usize = 6;
/// Steps of a delegated agent shown, newest last.
const SUBAGENT_STEPS: usize = 3;

/// The open session's transcript and where the reader is in it.
#[derive(Debug)]
pub struct Conversation {
    session: SessionId,
    transcript: Transcript,
    width: usize,
    rows: Vec<Option<Vec<String>>>,
    /// First visible block and row. `None` follows the newest text.
    top: Option<(usize, usize)>,
}

impl Conversation {
    /// An empty conversation, to be filled from the daemon.
    pub fn new(session: SessionId) -> Self {
        Self {
            session,
            transcript: Transcript::new(),
            width: 80,
            rows: Vec::new(),
            top: None,
        }
    }

    /// Which session this is.
    pub fn session(&self) -> &SessionId {
        &self.session
    }

    /// The folded transcript.
    pub fn transcript(&self) -> &Transcript {
        &self.transcript
    }

    /// Whether the view stays at the newest text.
    pub fn is_following(&self) -> bool {
        self.top.is_none()
    }

    /// Fold entries in. Returns `false` when one was missed, and the
    /// transcript has to be read again from its cursor.
    pub fn absorb(&mut self, entries: &[TranscriptEntry]) -> bool {
        for entry in entries {
            match self.transcript.apply(entry) {
                Applied::AlreadySeen => continue,
                Applied::Gap { .. } => {
                    self.refresh();
                    return false;
                }
                Applied::Added => {}
            }
        }
        self.refresh();
        true
    }

    /// Forget the layout of every block the fold may have changed.
    fn refresh(&mut self) {
        self.rows.resize(self.transcript.blocks().len(), None);
        if let Some(first) = self.transcript.take_changed() {
            self.rows[first..].fill(None);
        }
    }

    /// The card the agent is waiting on, and the id an answer goes to.
    pub fn waiting_on(&self) -> Option<(&str, &Block)> {
        let request = self.transcript.open_request()?;
        let card = self.transcript.blocks().iter().rev().find(|block| {
            matches!(block, Block::Question { id, .. } | Block::Plan { id, .. } if id == request)
        })?;
        Some((request, card))
    }

    /// Lay out for a new width, keeping the reader's place.
    pub fn resize(&mut self, width: usize) {
        if self.width != width {
            self.width = width;
            self.rows.fill(None);
            if let Some((block, row)) = self.top {
                let last = self.height_of(block).saturating_sub(1);
                self.top = Some((block, row.min(last)));
            }
        }
    }

    fn height_of(&mut self, block: usize) -> usize {
        if self.rows[block].is_none() {
            let transcript = &self.transcript;
            let mut rows = render(transcript, block, self.width.max(4));
            if !rows.is_empty() {
                rows.push(String::new());
            }
            self.rows[block] = Some(rows);
        }
        self.rows[block].as_ref().map_or(0, Vec::len)
    }

    /// Where the view starts when its last row is the newest one.
    fn foot(&mut self, height: usize) -> (usize, usize) {
        let mut wanted = height;
        for block in (0..self.rows.len()).rev() {
            let rows = self.height_of(block);
            if rows >= wanted {
                return (block, rows - wanted);
            }
            wanted -= rows;
        }
        (0, 0)
    }

    /// Scroll towards the start.
    pub fn scroll_up(&mut self, count: usize, height: usize) {
        let foot = self.foot(height);
        let (mut block, mut row) = self.top.unwrap_or(foot);
        let mut left = count;
        while left > row && block > 0 {
            left -= row;
            block -= 1;
            row = self.height_of(block);
        }
        let top = (block, row.saturating_sub(left));
        // Everything already fits: there is nowhere to scroll to.
        self.top = (top < foot).then_some(top);
    }

    /// Scroll towards the end, following again once it is reached.
    pub fn scroll_down(&mut self, count: usize, height: usize) {
        let Some((mut block, mut row)) = self.top else {
            return;
        };
        row += count;
        while block < self.rows.len() && row >= self.height_of(block) {
            row -= self.height_of(block);
            block += 1;
        }
        let top = (block, row);
        self.top = (top < self.foot(height)).then_some(top);
    }

    /// Jump to the newest text and stay there.
    pub fn follow(&mut self) {
        self.top = None;
    }

    /// The rows on screen: never more than `height`.
    pub fn visible(&mut self, height: usize) -> Vec<String> {
        let (first, skip) = match self.top {
            Some(top) => top,
            None => self.foot(height),
        };
        let mut shown = Vec::with_capacity(height);
        let mut skip = skip;
        for block in first..self.rows.len() {
            if shown.len() >= height {
                break;
            }
            self.height_of(block);
            let rows = self.rows[block].as_deref().unwrap_or_default();
            shown.extend(rows.iter().skip(skip).take(height - shown.len()).cloned());
            skip = 0;
        }
        shown
    }
}

/// `text` wrapped, with `first` before its first row and the rest aligned.
fn prefixed(first: &str, text: &str, style: Style, limit: usize) -> Vec<String> {
    let indent = width(first);
    wrap(text, limit.saturating_sub(indent))
        .into_iter()
        .enumerate()
        .map(|(index, row)| {
            let lead = if index == 0 {
                paint(Style::Accent, first)
            } else {
                " ".repeat(indent)
            };
            format!("{lead}{}", paint(style, &row))
        })
        .collect()
}

/// Agent prose. Headings and fences are told apart; the rest of the markdown
/// is left as written, which is how it reads in a terminal anyway.
fn prose(text: &str, limit: usize) -> Vec<String> {
    let text = sanitize(text);
    let mut rows = Vec::new();
    let mut fenced = false;
    for line in text.trim_end().split('\n') {
        let fence = line.trim_start().starts_with("```");
        let style = if fence {
            fenced = !fenced;
            Style::Muted
        } else if fenced {
            Style::Accent
        } else if line.starts_with('#') {
            Style::Strong
        } else {
            Style::Plain
        };
        rows.extend(wrap(line, limit).iter().map(|row| paint(style, row)));
    }
    rows
}

/// Numbered choices, as they are typed to be picked. The `chosen` one is
/// ticked.
fn choices<'a>(
    options: impl Iterator<Item = (&'a str, Option<&'a str>)>,
    chosen: Option<&str>,
    style: Style,
    limit: usize,
) -> Vec<String> {
    options
        .enumerate()
        .flat_map(|(index, (label, about))| {
            let picked = chosen == Some(label);
            let lead = format!("  {}{}. ", if picked { "✓ " } else { "" }, index + 1);
            let text = match about {
                Some(about) => format!("{label} — {about}"),
                None => label.to_string(),
            };
            let style = if picked { Style::Strong } else { style };
            prefixed(&lead, &sanitize(&text), style, limit)
        })
        .collect()
}

/// One of the questions a card asks, with what each choice means.
fn question_rows(
    question: &Question,
    chosen: Option<&str>,
    style: Style,
    limit: usize,
) -> Vec<String> {
    let text = match &question.header {
        Some(header) => format!("{header}: {}", question.question),
        None => question.question.clone(),
    };
    let mut rows = prefixed("? ", sanitize(&text).trim_end(), style, limit);
    let options = question
        .options
        .iter()
        .map(|choice| (choice.label.as_str(), choice.description.as_deref()));
    rows.extend(choices(options, chosen, style, limit));
    rows
}

/// What the reader said. A form's answers travel as JSON, which is not what
/// they said.
fn said(text: &str) -> String {
    match Answers::decode(text) {
        Some(given) if !given.answers.is_empty() => given
            .answers
            .iter()
            .map(|(question, picked)| match picked.is_empty() {
                true => format!("{question} –"),
                false => format!("{question} {}", picked.join(", ")),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => text.to_string(),
    }
}

fn render(transcript: &Transcript, index: usize, limit: usize) -> Vec<String> {
    match &transcript.blocks()[index] {
        Block::User { text } => {
            let text = sanitize(&said(text));
            prefixed("› ", text.trim_end(), Style::Strong, limit)
        }
        Block::Assistant { text } => prose(text, limit),
        Block::Reasoning { text } => {
            let text = sanitize(text);
            // Claude may say that it thought without saying what.
            if text.trim().is_empty() {
                return Vec::new();
            }
            prefixed(
                "· ",
                &head_of(text.trim(), REASONING_LINES),
                Style::Muted,
                limit,
            )
        }
        Block::Tool {
            name,
            input,
            output,
            is_error,
            ..
        } => {
            let (glyph, style) = match (output, is_error) {
                (None, _) => ("…", Style::Warning),
                (Some(_), true) => ("✗", Style::Error),
                (Some(_), false) => ("✓", Style::Success),
            };
            let label = if name.is_empty() {
                t!("transcript.tool").to_string()
            } else {
                sanitize(name)
            };
            let title = truncate(
                &format!("{label} {}", sanitize(input)),
                limit.saturating_sub(2),
            );
            let mut rows = vec![format!("{} {title}", paint(style, glyph))];
            let output = sanitize(output.as_deref().unwrap_or_default());
            if !output.trim().is_empty() {
                rows.extend(
                    head_of(output.trim_end(), OUTPUT_LINES)
                        .lines()
                        .map(|line| {
                            format!(
                                "  {}",
                                paint(Style::Muted, &cut(line, limit.saturating_sub(2)))
                            )
                        }),
                );
            }
            rows
        }
        Block::Tasks { items } => {
            let (done, total) = task_progress(items);
            let heading = format!("{} {done}/{total}", t!("transcript.tasks"));
            let mut rows = vec![paint(Style::Strong, &cut(&heading, limit))];
            for item in items {
                let (glyph, style) = match item.status {
                    TaskStatus::Completed => ("✓ ", Style::Muted),
                    TaskStatus::InProgress => ("▸ ", Style::Plain),
                    TaskStatus::Cancelled => ("– ", Style::Muted),
                    TaskStatus::Pending => ("○ ", Style::Plain),
                };
                rows.extend(prefixed(glyph, &sanitize(&item.label), style, limit));
            }
            rows
        }
        Block::Subagent {
            title,
            steps,
            summary,
            is_error,
            ..
        } => {
            let (state, style) = match (summary, is_error) {
                (None, _) => (t!("transcript.subagent.running"), Style::Warning),
                (Some(_), true) => (t!("transcript.subagent.failed"), Style::Error),
                (Some(_), false) => (t!("transcript.subagent.completed"), Style::Success),
            };
            let title = truncate(&sanitize(title), limit.saturating_sub(width(&state) + 3));
            let mut rows = vec![format!("◆ {title} {}", paint(style, &state))];
            let detail = match summary {
                Some(summary) => head_of(sanitize(summary).trim(), OUTPUT_LINES),
                None => steps[steps.len().saturating_sub(SUBAGENT_STEPS)..]
                    .iter()
                    .map(|step| sanitize(&step.text).replace('\n', " "))
                    .collect::<Vec<_>>()
                    .join("\n"),
            };
            if !detail.is_empty() {
                rows.extend(detail.lines().map(|line| {
                    format!(
                        "  {}",
                        paint(Style::Muted, &cut(line, limit.saturating_sub(2)))
                    )
                }));
            }
            rows
        }
        Block::Question {
            question,
            options,
            questions,
            answered,
            chosen,
            ..
        } => {
            let style = if *answered {
                Style::Muted
            } else {
                Style::Warning
            };
            let chosen = chosen.as_deref();
            if questions.is_empty() {
                let mut rows = prefixed("? ", sanitize(question).trim_end(), style, limit);
                let options = options.iter().map(|option| (option.as_str(), None));
                rows.extend(choices(options, chosen, style, limit));
                return rows;
            }
            let mut rows: Vec<_> = questions
                .iter()
                .flat_map(|question| question_rows(question, chosen, style, limit))
                .collect();
            if !answered && questions.len() > 1 {
                let hint = t!("tui.answer_each", count = questions.len());
                rows.extend(prefixed("  ", &hint, Style::Muted, limit));
            }
            rows
        }
        Block::Plan { plan, answered, .. } => {
            let style = if *answered {
                Style::Muted
            } else {
                Style::Warning
            };
            let mut rows = vec![paint(style, &cut(&t!("tui.plan"), limit))];
            rows.extend(prose(plan, limit));
            if !answered {
                let options = plan_options();
                let options = options.iter().map(|option| (option.as_str(), None));
                rows.extend(choices(options, None, style, limit));
            }
            rows
        }
        Block::TurnEnd {
            provider,
            model,
            reasoning_effort,
            service_tier,
            ..
        } => {
            let took = transcript
                .turn_timing(index)
                .and_then(|timing| timing.seconds)
                .map(duration_label);
            let ran = turn_provenance(
                provider.as_deref(),
                model.as_deref(),
                reasoning_effort.as_deref(),
                service_tier.as_deref(),
            );
            let label = [took, ran]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" · ");
            let line = cut(&format!("── {}", sanitize(&label)), limit);
            vec![paint(Style::Muted, line.trim_end())]
        }
        // An ordinary end is already said by the turn boundary.
        Block::Outcome { state, summary } => match state {
            SessionState::Failed | SessionState::Cancelled => {
                let (glyph, style) = if *state == SessionState::Failed {
                    ("✗ ", Style::Error)
                } else {
                    ("■ ", Style::Muted)
                };
                let text = summary.as_deref().unwrap_or(state.as_str());
                prefixed(glyph, sanitize(text).trim_end(), style, limit)
            }
            _ => Vec::new(),
        },
    }
}

/// A rule across `cells`, for between regions.
pub fn rule(cells: usize) -> String {
    paint(Style::Muted, &pad("", cells).replace(' ', "─"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ginka_protocol::{AgentEvent, TranscriptPayload};

    fn user(seq: u64, text: &str) -> TranscriptEntry {
        TranscriptEntry {
            seq,
            at: 0,
            payload: TranscriptPayload::User { text: text.into() },
        }
    }

    fn agent(seq: u64, event: AgentEvent) -> TranscriptEntry {
        TranscriptEntry {
            seq,
            at: 0,
            payload: TranscriptPayload::Agent { event },
        }
    }

    fn numbered(count: u64) -> Conversation {
        let mut conversation = Conversation::new(SessionId("s".into()));
        conversation.resize(20);
        let entries: Vec<_> = (1..=count)
            .map(|seq| user(seq, &format!("m{seq}")))
            .collect();
        assert!(conversation.absorb(&entries));
        conversation
    }

    fn plain(rows: Vec<String>) -> String {
        sanitize(&rows.join("\n"))
    }

    #[test]
    fn only_what_is_on_screen_is_laid_out() {
        let mut conversation = numbered(10_000);
        let rows = plain(conversation.visible(10));
        assert!(rows.contains("m10000"));
        let laid_out = conversation.rows.iter().flatten().count();
        assert!(laid_out <= 10, "{laid_out} blocks were laid out");
    }

    #[test]
    fn a_reader_who_scrolled_up_is_not_dragged_down() {
        let mut conversation = numbered(50);
        conversation.scroll_up(20, 10);
        let before = conversation.visible(10);
        conversation.absorb(&[user(51, "new")]);
        assert_eq!(conversation.visible(10), before);
        assert!(!conversation.is_following());

        conversation.scroll_down(1000, 10);
        assert!(conversation.is_following());
        assert!(plain(conversation.visible(10)).contains("new"));
    }

    #[test]
    fn scrolling_up_and_back_down_returns_to_the_same_rows() {
        let mut conversation = numbered(50);
        conversation.scroll_up(30, 10);
        let there = conversation.visible(10);
        conversation.scroll_up(7, 10);
        conversation.scroll_down(7, 10);
        assert_eq!(conversation.visible(10), there);
        conversation.scroll_up(1000, 10);
        assert!(plain(conversation.visible(10)).starts_with("› m1\n"));
    }

    #[test]
    fn reasoning_without_words_takes_no_row() {
        let mut conversation = numbered(1);
        conversation.absorb(&[agent(2, AgentEvent::Reasoning { text: "\n".into() })]);
        assert!(!plain(conversation.visible(10)).contains('·'));
    }

    #[test]
    fn a_short_conversation_does_not_scroll() {
        let mut conversation = numbered(2);
        conversation.scroll_up(5, 20);
        assert!(conversation.is_following());
    }

    #[test]
    fn streamed_text_redraws_its_block_and_a_gap_is_reported() {
        let mut conversation = numbered(1);
        let text = |text: &str| AgentEvent::TextDelta { text: text.into() };
        conversation.absorb(&[agent(2, text("hel"))]);
        conversation.visible(10);
        assert!(conversation.absorb(&[agent(3, text("lo"))]));
        assert!(plain(conversation.visible(10)).contains("hello"));
        assert!(!conversation.absorb(&[agent(5, text("!"))]));
    }

    #[test]
    fn rows_fit_and_carry_no_foreign_escapes() {
        let mut conversation = Conversation::new(SessionId("s".into()));
        conversation.resize(12);
        conversation.absorb(&[
            user(1, "とても長い日本語の質問です"),
            agent(
                2,
                AgentEvent::TextDelta {
                    text: "\x1b[2J# A heading that is long\n```\nlet x = 1;\n```".into(),
                },
            ),
        ]);
        let rows = conversation.visible(100);
        assert!(!rows.concat().contains("\x1b[2J"));
        for row in &rows {
            assert!(width(&sanitize(row)) <= 12, "{row:?}");
        }
    }
}
